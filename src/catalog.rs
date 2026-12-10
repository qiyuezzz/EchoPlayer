//! 定义页面、卡片和曲目模型。通过 `load` 将页面请求分派给对应的数据源。

mod discovery;
mod library;
mod recommendations;
mod search;

use crate::api::{Api, Result};
use qqmusic_api::{Credential, Song};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Page {
    Discover,
    Search {
        keyword: String,
        playlists: bool,
    },
    NewSongs,
    Categories,
    Category(String, String),
    Charts,
    Chart(String, String, String),
    Radios,
    Library,
    Liked,
    Daily,
    PersonalFm,
    Guess,
    Playlist {
        id: String,
        name: String,
        dir_id: Option<u64>,
    },
}

#[derive(Clone, Debug)]
pub struct Track {
    pub mid: String,
    pub id: Option<i64>,
    pub song_type: i64,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub seconds: u64,
    pub cover: String,
}

#[derive(Clone)]
pub struct Card {
    pub title: String,
    pub subtitle: String,
    pub icon: &'static str,
    pub cover: String,
    pub target: Page,
}

#[derive(Default)]
pub struct Content {
    pub tracks: Vec<Track>,
    pub cards: Vec<Card>,
    /// 下一次请求原样传回的游标，可能是页码或记录偏移量。None 表示停止翻页。
    pub next: Option<u64>,
    pub partial: bool,
}

impl Page {
    pub fn title(&self) -> &str {
        match self {
            Self::Discover => "频道",
            Self::Search { .. } => "搜索结果",
            Self::NewSongs => "新歌速递",
            Self::Categories => "歌单分类",
            Self::Charts => "排行榜",
            Self::Radios => "电台",
            Self::Library => "我的乐库",
            Self::Liked => "收藏列表",
            Self::Daily => "每日 30 首",
            Self::PersonalFm => "私人 FM",
            Self::Guess => "猜你喜欢",
            Self::Category(_, name) | Self::Chart(_, name, _) | Self::Playlist { name, .. } => name,
        }
    }

    pub fn needs_account(&self) -> bool {
        matches!(
            self,
            Self::Library
                | Self::Liked
                | Self::Daily
                | Self::PersonalFm
                | Self::Guess
                | Self::Playlist {
                    dir_id: Some(_),
                    ..
                }
        )
    }

    pub fn is_continuous_feed(&self) -> bool {
        matches!(self, Self::Guess | Self::PersonalFm)
    }

    pub fn intro(&self) -> &str {
        match self {
            Self::Library => "QQ 音乐中的自建歌单与收藏歌单。",
            Self::Liked => "在 QQ 音乐点过红心的歌曲。",
            Self::Search { keyword, .. } => keyword,
            _ => "",
        }
    }
}

impl Card {
    fn playlist(id: String, title: String, subtitle: String, cover: String) -> Self {
        let title = non_empty(title, "未命名歌单");
        Self {
            target: Page::Playlist {
                id,
                name: title.clone(),
                dir_id: None,
            },
            title,
            subtitle,
            cover,
            icon: "folder-music-symbolic",
        }
    }

    pub fn link(target: Page, subtitle: &str, icon: &'static str) -> Self {
        Self {
            title: target.title().to_owned(),
            subtitle: subtitle.to_owned(),
            icon,
            cover: String::new(),
            target,
        }
    }
}

pub fn channel_links() -> Vec<Card> {
    vec![
        Card::link(Page::NewSongs, "", "media-optical-symbolic"),
        Card::link(Page::Charts, "", "view-list-ordered-symbolic"),
        Card::link(Page::Categories, "", "folder-music-symbolic"),
        Card::link(Page::Radios, "", "network-wireless-symbolic"),
    ]
}

pub fn library_links() -> Vec<Card> {
    vec![
        Card::link(Page::Liked, "", "starred-symbolic"),
        Card::link(Page::Daily, "", "x-office-calendar-symbolic"),
        Card::link(Page::Guess, "", "audio-headphones-symbolic"),
        Card::link(Page::PersonalFm, "", "network-wireless-symbolic"),
    ]
}

/// 按页面加载一批内容。首次加载传入 0，后续使用上次返回的 `Content::next`。
pub async fn load(
    api: &Api,
    page: &Page,
    cursor: u64,
    credential: Option<&Credential>,
) -> Result<Content> {
    let client = api.client_for(credential)?;

    match page {
        Page::Discover => discovery::discover(&client).await,
        Page::Search {
            keyword,
            playlists: false,
        } => search::songs(api, &client, cursor, keyword).await,
        Page::Search {
            keyword,
            playlists: true,
        } => search::playlists(&client, cursor, keyword).await,
        Page::NewSongs => recommendations::new_songs(api, &client).await,
        Page::Categories => discovery::categories(&client).await,
        Page::Category(area_key, _) => discovery::category(&client, area_key).await,
        Page::Charts => discovery::charts(&client).await,
        Page::Chart(id, _, period) => discovery::chart(api, &client, cursor, id, period).await,
        Page::Radios => discovery::radios(&client).await,
        Page::Library => library::playlists(&client, credential).await,
        Page::Liked => library::liked(api, &client, cursor, credential).await,
        Page::Daily => recommendations::daily(api, &client, credential).await,
        Page::Guess => recommendations::guess(api, &client, cursor, credential).await,
        Page::PersonalFm => recommendations::personal_fm(api, &client, cursor, credential).await,
        Page::Playlist { id, dir_id, .. } => {
            library::playlist(api, &client, cursor, credential, id, *dir_id).await
        }
    }
}

fn valid_songs(mut songs: Vec<Song>) -> Vec<Song> {
    songs.retain(|song| valid_mid(&song.mid));
    songs
}

fn convert_songs(api: &Api, songs: Vec<Song>) -> Vec<Track> {
    api.remember(&songs);
    songs
        .into_iter()
        .map(|song| {
            let cover = song.cover_url(300);
            let artist = song
                .singer
                .iter()
                .map(|s| {
                    if s.name.is_empty() {
                        s.title.as_str()
                    } else {
                        s.name.as_str()
                    }
                })
                .filter(|s| !s.trim().is_empty())
                .collect::<Vec<_>>()
                .join(" / ");
            let title = if song.title.is_empty() {
                non_empty(song.name, "未命名歌曲")
            } else {
                song.title
            };
            let album = if song.album.name.is_empty() {
                song.album.title
            } else {
                song.album.name
            };
            Track {
                mid: song.mid,
                id: (song.id > 0).then_some(song.id),
                song_type: song.r#type.max(0),
                title,
                artist,
                album,
                seconds: song.interval.max(0) as u64,
                cover,
            }
        })
        .collect()
}

fn valid_mid(mid: &str) -> bool {
    !mid.is_empty() && mid.len() <= 64 && mid.bytes().all(|c| c.is_ascii_alphanumeric())
}

fn non_empty(value: String, fallback: &str) -> String {
    if value.trim().is_empty() {
        fallback.into()
    } else {
        value
    }
}

pub fn time(seconds: u64) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playlist_card_uses_the_same_fallback_for_navigation() {
        let card = Card::playlist("42".into(), String::new(), String::new(), String::new());
        assert_eq!(card.title, "未命名歌单");
        assert_eq!(
            card.target,
            Page::Playlist {
                id: "42".into(),
                name: card.title,
                dir_id: None,
            }
        );
    }

    #[test]
    fn filters_invalid_song_ids_without_reordering_tracks() {
        let songs = ["A9", "", "bad-id", &"x".repeat(65), "B2"]
            .into_iter()
            .map(|mid| Song {
                mid: mid.into(),
                ..Default::default()
            })
            .collect();
        let mids: Vec<_> = valid_songs(songs)
            .into_iter()
            .map(|song| song.mid)
            .collect();
        assert_eq!(mids, ["A9", "B2"]);
    }
}
