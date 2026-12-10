//! 异步下载并缓存封面纹理，按播放请求更新背景和 MPRIS 封面地址。

use super::Ui;
use adw::prelude::*;
use gtk::{gdk, glib};
use std::rc::Rc;

impl Ui {
    pub fn artwork(&self, url: String, picture: &gtk::Picture) {
        self.load_artwork(url, &[picture], None);
    }

    pub fn player_artwork(
        self: &Rc<Self>,
        url: String,
        main_picture: &gtk::Picture,
        mini_picture: &gtk::Picture,
        sheet_picture: &gtk::Picture,
        request: u64,
    ) {
        self.load_artwork(
            url,
            &[main_picture, mini_picture, sheet_picture],
            Some((self, request)),
        );
    }

    fn load_artwork(
        &self,
        url: String,
        pictures: &[&gtk::Picture],
        player_req: Option<(&Rc<Self>, u64)>,
    ) {
        for pic in pictures {
            pic.set_paintable(None::<&gdk::Texture>);
        }
        if url.is_empty() {
            if player_req.is_some() {
                self.theme.set_texture(None);
                self.player.set_mpris_art_url(None);
            }
            return;
        }
        if let Some(texture) = self.artwork_cache.borrow().get(&url) {
            for pic in pictures {
                pic.set_paintable(Some(texture));
            }
            if player_req.is_some() {
                self.theme.set_texture(Some(texture));
                if let Some(uri) = crate::mpris::cached_art_uri(&url) {
                    self.player.set_mpris_art_url(Some(uri));
                }
            }
            return;
        }
        let api = self.api.clone();
        let fetch_url = url.clone();
        let save_for_mpris = player_req.is_some();
        let task = self.runtime.spawn(async move {
            let bytes = api.artwork(fetch_url.clone()).await?;
            let art_uri = if save_for_mpris {
                crate::mpris::cache_art_bytes(&fetch_url, &bytes)
            } else {
                None
            };
            Some((bytes, art_uri))
        });
        let weak_pics = pictures
            .iter()
            .map(|pic| pic.downgrade())
            .collect::<Vec<_>>();
        let cache = self.artwork_cache.clone();
        let player_target = player_req.map(|(ui, req)| (Rc::downgrade(ui), req));
        glib::spawn_future_local(async move {
            let fetched = task.await.ok().flatten();
            let (decoded, art_uri) = match fetched {
                Some((bytes, art_uri)) => (
                    gdk::Texture::from_bytes(&glib::Bytes::from_owned(bytes)).ok(),
                    art_uri,
                ),
                None => (None, None),
            };
            if let Some(ref texture) = decoded {
                let mut map = cache.borrow_mut();
                if map.len() >= 200 {
                    map.clear();
                }
                map.insert(url, texture.clone());
            }
            if let Some(ref texture) = decoded {
                for weak_pic in weak_pics {
                    if let Some(picture) = weak_pic.upgrade() {
                        picture.set_paintable(Some(texture));
                    }
                }
            }
            // 旧封面仍可进入缓存，但只有当前曲目能更新全局背景和桌面媒体信息。
            if let Some((weak_ui, req)) = player_target
                && let Some(ui) = weak_ui.upgrade()
                && ui.player.is_request(req)
            {
                ui.theme.set_texture(decoded.as_ref());
                if art_uri.is_some() {
                    ui.player.set_mpris_art_url(art_uri);
                }
            }
        });
    }
}
