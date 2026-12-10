//! 加载个人歌单、收藏歌曲及歌单详情，区分自建歌单目录和公开歌单标识。

use super::{Card, Content, Page, convert_songs, non_empty, valid_songs};
use crate::api::{Api, Error, Result};
use qqmusic_api::Credential;

use qqmusic_api::{
    CancellationToken,
    account::{AccountRead, read_page},
    models::songlist::GetSonglistDetailResponse,
};
use serde_json::Value;

pub(super) async fn playlists(
    client: &qqmusic_api::Client,
    credential: Option<&Credential>,
) -> Result<Content> {
    let mut output = Content::default();
    let cred = credential.ok_or_else(|| Error::new("请先登录 QQ 音乐"))?;
    let owned_page = read_page(
        client,
        cred,
        AccountRead::OwnedPlaylists,
        0,
        50,
        CancellationToken::new(),
    )
    .await
    .map_err(Error::from_qm)?;
    let owned_json: Value =
        serde_json::from_slice(&owned_page.compatibility_json().map_err(Error::from_qm)?)
            .map_err(|_| Error::new("自建歌单解析失败"))?;
    let owned_rows = owned_json
        .pointer("/req/data/v_playlist")
        .or_else(|| owned_json.pointer("/req/data/playlist"))
        .or_else(|| owned_json.pointer("/req_0/data/v_playlist"))
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    output
        .cards
        .extend(parse_account_playlists(owned_rows, true));

    if !cred.encrypt_uin.trim().is_empty()
        && let Ok(fav_page) = read_page(
            client,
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
        output
            .cards
            .extend(parse_account_playlists(fav_rows, false));
    }
    Ok(output)
}

pub(super) async fn liked(
    api: &Api,
    client: &qqmusic_api::Client,
    cursor: u64,
    credential: Option<&Credential>,
) -> Result<Content> {
    let mut output = Content::default();
    let cred = credential.ok_or_else(|| Error::new("请先登录 QQ 音乐"))?;
    let page_resp = read_page(
        client,
        cred,
        AccountRead::FavoriteSongs,
        cursor,
        40,
        CancellationToken::new(),
    )
    .await
    .map_err(Error::from_qm)?;
    let songs = valid_songs(crate::api::parse_liked_page_songs(
        &page_resp.compatibility_json().map_err(Error::from_qm)?,
    )?);
    api.remember_liked_songs(cred.musicid, &songs);
    output.tracks = convert_songs(api, songs);
    output.next = page_resp.next_offset;
    Ok(output)
}

pub(super) async fn playlist(
    api: &Api,
    client: &qqmusic_api::Client,
    cursor: u64,
    credential: Option<&Credential>,
    id: &str,
    dir_id: Option<u64>,
) -> Result<Content> {
    let mut output = Content::default();
    // 自建歌单需要账号和目录编号。收藏的公开歌单只使用歌单 ID。
    if let (Some(cred), Some(dir_id)) = (credential, dir_id) {
        let page_resp = read_page(
            client,
            cred,
            AccountRead::OwnedPlaylistTracks {
                tid: id.to_owned(),
                dir_id,
            },
            cursor,
            40,
            CancellationToken::new(),
        )
        .await
        .map_err(Error::from_qm)?;
        let envelope: Value =
            serde_json::from_slice(&page_resp.compatibility_json().map_err(Error::from_qm)?)
                .map_err(|_| Error::new("歌单详情解析失败"))?;
        let data = envelope
            .pointer("/req/data")
            .or_else(|| envelope.pointer("/req_0/data"))
            .ok_or_else(|| Error::new("歌单结构已变化"))?;
        let detail: GetSonglistDetailResponse =
            serde_json::from_value(data.clone()).map_err(|_| Error::new("歌单歌曲解析失败"))?;
        let songs = valid_songs(detail.songs);
        output.tracks = convert_songs(api, songs);
        output.next = page_resp.next_offset;
    } else {
        let songlist_id: i64 = id.parse().map_err(|_| Error::new("无效的歌单标识"))?;
        let page_num = (cursor / 40 + 1) as i64;
        let detail = client
            .songlist
            .get_detail(songlist_id, 0, 40, page_num, false, false, false)
            .await
            .map_err(Error::from_qm)?;
        let fetched = detail.songs.len() as u64;
        let songs = valid_songs(detail.songs);
        output.tracks = convert_songs(api, songs);
        let more = detail.hasmore > 0 || (cursor + fetched < detail.total.max(0) as u64);
        output.next = (more && fetched > 0).then_some(cursor + fetched);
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_owned_playlists_use_a_private_directory() {
        let rows = [
            json!({"tid": 12, "dirId": 201}),
            json!({"dissid": "42", "dirid": "3", "dirName": "Mix"}),
        ];
        let owned = parse_account_playlists(&rows, true);
        assert_eq!(owned.len(), 1);
        assert_eq!(
            owned[0].target,
            Page::Playlist {
                id: "42".into(),
                name: "Mix".into(),
                dir_id: Some(3),
            }
        );
        let collected = parse_account_playlists(&rows[1..], false);
        assert!(matches!(
            collected[0].target,
            Page::Playlist { dir_id: None, .. }
        ));
    }
}
