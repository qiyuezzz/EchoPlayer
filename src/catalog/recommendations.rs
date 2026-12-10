//! 加载新歌、每日推荐、猜你喜欢和私人 FM，按各接口的分页约定生成下一页游标。

use super::{Content, convert_songs, valid_songs};
use crate::api::{Api, Error, Result};
use qqmusic_api::Credential;

use qqmusic_api::models::recommend::{GuessRecommendRequest, RadarRecommendRequest};

pub(super) async fn new_songs(api: &Api, client: &qqmusic_api::Client) -> Result<Content> {
    let mut output = Content::default();
    let songs = valid_songs(
        client
            .recommend
            .get_web_newsongs(5)
            .await
            .map_err(Error::from_qm)?,
    );
    output.tracks = convert_songs(api, songs);
    Ok(output)
}

pub(super) async fn daily(
    api: &Api,
    client: &qqmusic_api::Client,
    credential: Option<&Credential>,
) -> Result<Content> {
    let mut output = Content::default();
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
    let songs = valid_songs(detail.songs);
    output.tracks = convert_songs(api, songs);
    Ok(output)
}

pub(super) async fn guess(
    api: &Api,
    client: &qqmusic_api::Client,
    cursor: u64,
    credential: Option<&Credential>,
) -> Result<Content> {
    let mut output = Content::default();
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
    // 猜你喜欢使用原始记录偏移量，私人 FM 则使用页码。
    let count = resp.songs.len() as u64;
    let songs = valid_songs(resp.songs);
    output.tracks = convert_songs(api, songs);
    output.next = (!output.tracks.is_empty()).then_some(cursor + count);
    Ok(output)
}

pub(super) async fn personal_fm(
    api: &Api,
    client: &qqmusic_api::Client,
    cursor: u64,
    credential: Option<&Credential>,
) -> Result<Content> {
    let mut output = Content::default();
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
    let songs = valid_songs(resp.songs);
    let has_songs = !songs.is_empty();
    output.tracks = convert_songs(api, songs);
    output.next = (resp.has_more && has_songs).then_some(cursor + 1);
    Ok(output)
}
