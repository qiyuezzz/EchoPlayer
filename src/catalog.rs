use qqmusic_api::{
    CancellationToken, Credential, SearchType, Song,
    account::{AccountRead, read_page},
    models::{
        discovery::FeedCardKind,
        recommend::{GuessRecommendRequest, RadarRecommendRequest},
        songlist::GetSonglistDetailResponse,
    },
};
use serde_json::Value;

use crate::api::{Api, Error, Result};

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
            Self::Category(_, name)
            | Self::Chart(_, name, _)
            | Self::Playlist { name, .. } => name,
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

pub async fn load(
    api: &Api,
    page: &Page,
    cursor: u64,
    credential: Option<&Credential>,
) -> Result<Content> {
    let client = api.client_for(credential)?;
    let mut output = Content::default();

    match page {
        Page::Discover => {
            let items = client
                .recommend
                .get_web_songlists(0, 18)
                .await
                .map_err(Error::from_qm)?;
            output.cards = items
                .into_iter()
                .map(|item| Card {
                    title: non_empty(item.title, "未命名歌单"),
                    subtitle: item.creator,
                    icon: "folder-music-symbolic",
                    cover: item.cover_url,
                    target: Page::Playlist {
                        id: item.id.to_string(),
                        name: String::new(),
                        dir_id: None,
                    },
                })
                .map(|mut card| {
                    if let Page::Playlist { ref mut name, .. } = card.target {
                        *name = card.title.clone();
                    }
                    card
                })
                .collect();
        }
        Page::Search {
            keyword,
            playlists: false,
        } => {
            let page_num = (cursor + 1) as i64;
            let resp = client
                .search
                .search_by_type(keyword, SearchType::Song, 20, page_num, &[], None, false)
                .await
                .map_err(Error::from_qm)?;
            let songs: Vec<Song> = resp
                .song
                .into_iter()
                .map(|s| s.base)
                .filter(|s| valid_mid(&s.mid))
                .collect();
            let count = songs.len() as i64;
            let has_more = count > 0 && page_num * 20 < resp.total_num;
            output.tracks = convert_songs(api, songs);
            output.next = has_more.then_some(cursor + 1);
        }
        Page::Search {
            keyword,
            playlists: true,
        } => {
            let page_num = (cursor + 1) as i64;
            let resp = client
                .search
                .search_songlists(keyword, 18, page_num)
                .await
                .map_err(Error::from_qm)?;
            let has_more = !resp.items.is_empty() && page_num * 18 < resp.total;
            output.cards = resp
                .items
                .into_iter()
                .filter(|item| !item.id.is_empty())
                .map(|item| {
                    let title = non_empty(item.title, "未命名歌单");
                    Card {
                        target: Page::Playlist {
                            id: item.id,
                            name: title.clone(),
                            dir_id: None,
                        },
                        title,
                        subtitle: item.creator,
                        icon: "folder-music-symbolic",
                        cover: item.artwork_url,
                    }
                })
                .collect();
            output.next = has_more.then_some(cursor + 1);
        }
        Page::NewSongs => {
            let songs: Vec<Song> = client
                .recommend
                .get_web_newsongs(5)
                .await
                .map_err(Error::from_qm)?
                .into_iter()
                .filter(|s| valid_mid(&s.mid))
                .collect();
            output.tracks = convert_songs(api, songs);
        }
        Page::Categories => {
            let items = client
                .discovery
                .categories()
                .await
                .map_err(Error::from_qm)?;
            output.cards = items
                .into_iter()
                .map(|cat| Card {
                    target: Page::Category(cat.area_key, cat.title.clone()),
                    title: cat.title,
                    subtitle: String::new(),
                    icon: "folder-music-symbolic",
                    cover: cat.cover_url,
                })
                .collect();
        }
        Page::Category(area_key, _) => {
            let area = client
                .discovery
                .area(area_key)
                .await
                .map_err(Error::from_qm)?;
            output.cards = area
                .shelves
                .into_iter()
                .flat_map(|shelf| shelf.cards)
                .filter(|c| {
                    !c.id.is_empty()
                        && matches!(c.kind, FeedCardKind::Playlist | FeedCardKind::Songlist)
                })
                .map(|c| {
                    let title = non_empty(c.title, "未命名歌单");
                    Card {
                        target: Page::Playlist {
                            id: c.id,
                            name: title.clone(),
                            dir_id: None,
                        },
                        title,
                        subtitle: c.subtitle,
                        icon: "folder-music-symbolic",
                        cover: c.cover_url,
                    }
                })
                .collect();
        }
        Page::Charts => {
            let resp = client.top.get_category().await.map_err(Error::from_qm)?;
            output.cards = resp
                .group
                .into_iter()
                .flat_map(|group| {
                    let group_name = group.name;
                    group.toplist.into_iter().filter_map(move |top| {
                        (top.id > 0).then(|| {
                            let title = non_empty(top.name, "排行榜");
                            let cover = if !top.front_pic_url.is_empty() {
                                top.front_pic_url
                            } else {
                                top.head_pic_url
                            };
                            Card {
                                target: Page::Chart(
                                    top.id.to_string(),
                                    title.clone(),
                                    top.period,
                                ),
                                title,
                                subtitle: group_name.clone(),
                                icon: "view-list-ordered-symbolic",
                                cover,
                            }
                        })
                    })
                })
                .collect();
        }
        Page::Chart(id, _, period) => {
            let top_id: u64 = id
                .parse()
                .map_err(|_| Error::new("无效的排行榜标识"))?;
            let songs = if !period.is_empty() {
                match client
                    .top
                    .get_web_detail(top_id, cursor as u32, 40, period)
                    .await
                {
                    Ok(detail) => detail.songs,
                    Err(_) => {
                        let page_num = (cursor / 40 + 1) as i64;
                        client
                            .top
                            .get_detail(top_id as i64, 40, page_num, false)
                            .await
                            .map_err(Error::from_qm)?
                            .songs
                    }
                }
            } else {
                let page_num = (cursor / 40 + 1) as i64;
                client
                    .top
                    .get_detail(top_id as i64, 40, page_num, false)
                    .await
                    .map_err(Error::from_qm)?
                    .songs
            };
            let fetched = songs.len() as u64;
            let songs: Vec<Song> = songs.into_iter().filter(|s| valid_mid(&s.mid)).collect();
            output.tracks = convert_songs(api, songs);
            output.next = (fetched >= 40).then_some(cursor + fetched);
        }
        Page::Radios => {
            let items = client
                .discovery
                .podcasts()
                .await
                .map_err(Error::from_qm)?;
            output.cards = items
                .into_iter()
                .filter(|c| c.id.parse::<u64>().is_ok())
                .map(|c| {
                    let title = non_empty(c.title, "电台");
                    Card {
                        target: Page::Playlist {
                            id: c.id,
                            name: title.clone(),
                            dir_id: None,
                        },
                        title,
                        subtitle: c.subtitle,
                        icon: "network-wireless-symbolic",
                        cover: c.cover_url,
                    }
                })
                .collect();
        }
        Page::Library => {
            let cred = credential.ok_or_else(|| Error::new("请先登录 QQ 音乐"))?;
            let owned_page = read_page(
                &client,
                cred,
                AccountRead::OwnedPlaylists,
                0,
                50,
                CancellationToken::new(),
            )
            .await
            .map_err(Error::from_qm)?;
            let owned_json: Value = serde_json::from_slice(
                &owned_page.compatibility_json().map_err(Error::from_qm)?,
            )
            .map_err(|_| Error::new("自建歌单解析失败"))?;
            let owned_rows = owned_json
                .pointer("/req/data/v_playlist")
                .or_else(|| owned_json.pointer("/req/data/playlist"))
                .or_else(|| owned_json.pointer("/req_0/data/v_playlist"))
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or_default();
            output.cards.extend(parse_account_playlists(owned_rows, true));

            if !cred.encrypt_uin.trim().is_empty()
                && let Ok(fav_page) = read_page(
                    &client,
                    cred,
                    AccountRead::CollectedPlaylists,
                    0,
                    50,
                    CancellationToken::new(),
                )
                .await
                && let Ok(bytes) = fav_page.compatibility_json()
                && let Ok(fav_json) = serde_json::from_slice::<Value>(&bytes)
            {
                let fav_rows = fav_json
                    .pointer("/req/data/v_list")
                    .or_else(|| fav_json.pointer("/req/data/v_playlist"))
                    .or_else(|| fav_json.pointer("/req_0/data/v_list"))
                    .and_then(Value::as_array)
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                output.cards.extend(parse_account_playlists(fav_rows, false));
            }
        }
        Page::Liked => {
            let cred = credential.ok_or_else(|| Error::new("请先登录 QQ 音乐"))?;
            let page_resp = read_page(
                &client,
                cred,
                AccountRead::FavoriteSongs,
                cursor,
                40,
                CancellationToken::new(),
            )
            .await
            .map_err(Error::from_qm)?;
            let envelope: Value = serde_json::from_slice(
                &page_resp.compatibility_json().map_err(Error::from_qm)?,
            )
            .map_err(|_| Error::new("收藏列表解析失败"))?;
            let data = envelope
                .pointer("/req/data")
                .or_else(|| envelope.pointer("/req_0/data"))
                .ok_or_else(|| Error::new("收藏列表结构已变化"))?;
            let detail: GetSonglistDetailResponse =
                serde_json::from_value(data.clone()).map_err(|_| Error::new("收藏歌曲解析失败"))?;
            let songs: Vec<Song> = detail
                .songs
                .into_iter()
                .filter(|s| valid_mid(&s.mid))
                .collect();
            api.remember_liked_songs(cred.musicid, &songs);
            output.tracks = convert_songs(api, songs);
            output.next = page_resp.next_offset;
        }
        Page::Daily => {
            let cred = credential.ok_or_else(|| Error::new("请先登录 QQ 音乐"))?;
            let daily = client
                .recommend
                .get_daily_recommendation(Some(cred))
                .await
                .map_err(Error::from_qm)?;
            let detail = client
                .songlist
                .get_detail(daily.songlist_id, 0, 40, 1, false, false, false)
                .await
                .map_err(Error::from_qm)?;
            let songs: Vec<Song> = detail
                .songs
                .into_iter()
                .filter(|s| valid_mid(&s.mid))
                .collect();
            output.tracks = convert_songs(api, songs);
        }
        Page::Guess => {
            let cred = credential.ok_or_else(|| Error::new("请先登录 QQ 音乐"))?;
            let req = GuessRecommendRequest {
                limit: 30,
                offset: cursor as u32,
                seed_song_ids: Vec::new(),
            };
            let resp = client
                .recommend
                .get_guess_recommend_with_request(&req, Some(cred))
                .await
                .map_err(Error::from_qm)?;
            let count = resp.songs.len() as u64;
            let songs: Vec<Song> = resp
                .songs
                .into_iter()
                .filter(|s| valid_mid(&s.mid))
                .collect();
            output.tracks = convert_songs(api, songs);
            output.next = (!output.tracks.is_empty()).then_some(cursor + count);
        }
        Page::PersonalFm => {
            let cred = credential.ok_or_else(|| Error::new("请先登录 QQ 音乐"))?;
            let req = RadarRecommendRequest {
                page: (cursor + 1) as u32,
                ..Default::default()
            };
            let resp = client
                .recommend
                .get_radar_recommend_with_request(&req, Some(cred))
                .await
                .map_err(Error::from_qm)?;
            let songs: Vec<Song> = resp
                .songs
                .into_iter()
                .filter(|s| valid_mid(&s.mid))
                .collect();
            let has_songs = !songs.is_empty();
            output.tracks = convert_songs(api, songs);
            output.next = (resp.has_more && has_songs).then_some(cursor + 1);
        }
        Page::Playlist { id, dir_id, .. } => {
            if let (Some(cred), Some(dir_id)) = (credential, dir_id) {
                let page_resp = read_page(
                    &client,
                    cred,
                    AccountRead::OwnedPlaylistTracks {
                        tid: id.clone(),
                        dir_id: *dir_id,
                    },
                    cursor,
                    40,
                    CancellationToken::new(),
                )
                .await
                .map_err(Error::from_qm)?;
                let envelope: Value = serde_json::from_slice(
                    &page_resp.compatibility_json().map_err(Error::from_qm)?,
                )
                .map_err(|_| Error::new("歌单详情解析失败"))?;
                let data = envelope
                    .pointer("/req/data")
                    .or_else(|| envelope.pointer("/req_0/data"))
                    .ok_or_else(|| Error::new("歌单结构已变化"))?;
                let detail: GetSonglistDetailResponse = serde_json::from_value(data.clone())
                    .map_err(|_| Error::new("歌单歌曲解析失败"))?;
                let songs: Vec<Song> = detail
                    .songs
                    .into_iter()
                    .filter(|s| valid_mid(&s.mid))
                    .collect();
                output.tracks = convert_songs(api, songs);
                output.next = page_resp.next_offset;
            } else {
                let songlist_id: i64 = id
                    .parse()
                    .map_err(|_| Error::new("无效的歌单标识"))?;
                let page_num = (cursor / 40 + 1) as i64;
                let detail = client
                    .songlist
                    .get_detail(songlist_id, 0, 40, page_num, false, false, false)
                    .await
                    .map_err(Error::from_qm)?;
                let fetched = detail.songs.len() as u64;
                let songs: Vec<Song> = detail
                    .songs
                    .into_iter()
                    .filter(|s| valid_mid(&s.mid))
                    .collect();
                output.tracks = convert_songs(api, songs);
                let more = detail.hasmore > 0 || (cursor + fetched < detail.total.max(0) as u64);
                output.next = (more && fetched > 0).then_some(cursor + fetched);
            }
        }
    }

    Ok(output)
}

fn parse_account_playlists(rows: &[Value], owned_list: bool) -> Vec<Card> {
    rows.iter()
        .filter_map(|item| {
            let id = ["tid", "dissid", "dissId", "disstid", "id"]
                .iter()
                .find_map(|key| ident(&item[key]))?;
            let dir = number(&item["dirId"]).or_else(|| number(&item["dirid"]));
            let mode = number(&item["dirType"]).unwrap_or(0);
            if owned_list && dir == Some(201) {
                return None;
            }
            let owned = owned_list && dir.is_some_and(|d| d > 0 && d < 200) && mode == 0;
            let name = non_empty(
                text(item, &["dirName", "title", "dissname", "diss_name", "name"]),
                "未命名歌单",
            );
            let subtitle = if owned {
                "自建歌单".to_owned()
            } else {
                let creator = text(&item["creator"], &["nick", "name"]);
                if creator.is_empty() {
                    let nick = text(item, &["creator_name", "nickname", "diss_author"]);
                    if nick.is_empty() {
                        "收藏歌单".into()
                    } else {
                        nick
                    }
                } else {
                    creator
                }
            };
            let cover = text(
                item,
                &[
                    "picurl",
                    "picUrl",
                    "bigpicUrl",
                    "cover",
                    "diss_cover",
                    "diss_pic",
                    "logo",
                ],
            );
            Some(Card {
                target: Page::Playlist {
                    id,
                    name: name.clone(),
                    dir_id: owned.then(|| dir.unwrap_or(0)).filter(|d| *d > 0),
                },
                title: name,
                subtitle,
                icon: "folder-music-symbolic",
                cover,
            })
        })
        .collect()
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

fn text(value: &Value, keys: &[&str]) -> String {
    keys.iter()
        .filter_map(|key| value[key].as_str())
        .find(|text| !text.trim().is_empty())
        .unwrap_or_default()
        .to_owned()
}

fn number(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str()?.parse().ok())
}

fn ident(value: &Value) -> Option<String> {
    number(value).filter(|id| *id > 0).map(|id| id.to_string())
}

pub fn time(seconds: u64) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
}
