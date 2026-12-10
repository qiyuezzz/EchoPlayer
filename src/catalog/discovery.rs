//! 加载发现页、分类、排行榜和电台，将各接口结果转换成可导航的卡片或曲目。

use super::{Card, Content, Page, convert_songs, non_empty, valid_songs};
use crate::api::{Api, Error, Result};

use qqmusic_api::models::discovery::FeedCardKind;

pub(super) async fn discover(client: &qqmusic_api::Client) -> Result<Content> {
    let mut output = Content::default();
    let items = client
        .recommend
        .get_web_songlists(0, 18)
        .await
        .map_err(Error::from_qm)?;
    output.cards = items
        .into_iter()
        .map(|item| {
            Card::playlist(
                item.id.to_string(),
                item.title,
                item.creator,
                item.cover_url,
            )
        })
        .collect();
    Ok(output)
}

pub(super) async fn categories(client: &qqmusic_api::Client) -> Result<Content> {
    let mut output = Content::default();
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
    Ok(output)
}

pub(super) async fn category(client: &qqmusic_api::Client, area_key: &str) -> Result<Content> {
    let mut output = Content::default();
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
            !c.id.is_empty() && matches!(c.kind, FeedCardKind::Playlist | FeedCardKind::Songlist)
        })
        .map(|c| Card::playlist(c.id, c.title, c.subtitle, c.cover_url))
        .collect();
    Ok(output)
}

pub(super) async fn charts(client: &qqmusic_api::Client) -> Result<Content> {
    let mut output = Content::default();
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
                        target: Page::Chart(top.id.to_string(), title.clone(), top.period),
                        title,
                        subtitle: group_name.clone(),
                        icon: "view-list-ordered-symbolic",
                        cover,
                    }
                })
            })
        })
        .collect();
    Ok(output)
}

pub(super) async fn chart(
    api: &Api,
    client: &qqmusic_api::Client,
    cursor: u64,
    id: &str,
    period: &str,
) -> Result<Content> {
    let mut output = Content::default();
    let top_id: u64 = id.parse().map_err(|_| Error::new("无效的排行榜标识"))?;
    let songs = if !period.is_empty()
        && let Ok(detail) = client
            .top
            .get_web_detail(top_id, cursor as u32, 40, period)
            .await
    {
        detail.songs
    } else {
        let page_num = (cursor / 40 + 1) as i64;
        client
            .top
            .get_detail(top_id as i64, 40, page_num, false)
            .await
            .map_err(Error::from_qm)?
            .songs
    };
    // 偏移量按服务端返回的记录数推进，过滤掉无效歌曲后仍要跳过这些记录。
    let fetched = songs.len() as u64;
    let songs = valid_songs(songs);
    output.tracks = convert_songs(api, songs);
    output.next = (fetched >= 40).then_some(cursor + fetched);
    Ok(output)
}

pub(super) async fn radios(client: &qqmusic_api::Client) -> Result<Content> {
    let mut output = Content::default();
    let items = client.discovery.podcasts().await.map_err(Error::from_qm)?;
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
    Ok(output)
}
