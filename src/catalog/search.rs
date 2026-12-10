//! 分别处理歌曲和歌单搜索，将界面的零基游标转换成搜索接口的一基页码。

use super::{Card, Content, convert_songs, valid_mid};
use crate::api::{Api, Error, Result};
use qqmusic_api::Song;

use qqmusic_api::SearchType;

pub(super) async fn songs(
    api: &Api,
    client: &qqmusic_api::Client,
    cursor: u64,
    keyword: &str,
) -> Result<Content> {
    let mut output = Content::default();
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
    Ok(output)
}

pub(super) async fn playlists(
    client: &qqmusic_api::Client,
    cursor: u64,
    keyword: &str,
) -> Result<Content> {
    let mut output = Content::default();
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
        .map(|item| Card::playlist(item.id, item.title, item.creator, item.artwork_url))
        .collect();
    output.next = has_more.then_some(cursor + 1);
    Ok(output)
}
