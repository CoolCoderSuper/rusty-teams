//! What PowerPoint Live needs to know of a deck before it can draw it.

use serde::Deserialize;
use serde_json::Value;
use session::Scope;
use url::Url;

use crate::client::Graph;
use crate::error::{Error, Result};
use crate::files::FILES_SCOPE;
use crate::urls;

const VIEWER_HOST: &str = ".officeapps.live.com";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deck {
    pub name: String,
    pub size: u64,
    pub etag: String,
    /// Opens the file without a sign-in for about an hour, so it never goes to a log.
    pub download_url: String,
    /// The PowerPoint of the region in which the file lies.
    pub viewer_url: String,
    pub font_catalog_url: Option<String>,
    pub site_id: String,
    pub unique_id: String,
    pub web_dav_url: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Item {
    name: String,
    #[serde(default)]
    size: u64,
    #[serde(default, rename = "eTag")]
    etag: String,
    #[serde(rename = "@microsoft.graph.downloadUrl")]
    download_url: Option<String>,
    open_with: Option<OpenWith>,
    #[serde(default)]
    sharepoint_ids: SharepointIds,
    #[serde(default)]
    web_dav_url: String,
}

#[derive(Deserialize)]
struct OpenWith {
    wac: Option<Wac>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Wac {
    application_url: Option<String>,
    custom_font_catalog_url: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct SharepointIds {
    site_id: String,
    list_item_unique_id: String,
}

fn is_viewer(address: &str) -> bool {
    Url::parse(address).is_ok_and(|url| {
        url.scheme() == "https"
            && url
                .host_str()
                .is_some_and(|host| host.ends_with(VIEWER_HOST))
    })
}

fn parse_deck(body: Value) -> Result<Deck> {
    let item: Item = serde_json::from_value(body)?;
    let missing = |what: &str| Error::Download(format!("the deck has no {what}"));
    let wac = item.open_with.and_then(|open_with| open_with.wac);
    let wac = wac.ok_or_else(|| missing("viewer"))?;
    Ok(Deck {
        name: item.name,
        size: item.size,
        etag: item.etag,
        download_url: (item.download_url.filter(|url| !url.is_empty()))
            .ok_or_else(|| missing("download link"))?,
        viewer_url: (wac.application_url.filter(|url| is_viewer(url)))
            .ok_or_else(|| missing("viewer"))?,
        font_catalog_url: wac.custom_font_catalog_url,
        site_id: item.sharepoint_ids.site_id,
        unique_id: item.sharepoint_ids.list_item_unique_id,
        web_dav_url: item.web_dav_url,
    })
}

impl Graph {
    pub async fn deck(&self, drive_id: &str, item_id: &str) -> Result<Deck> {
        let url = urls::deck(drive_id, item_id);
        parse_deck(self.get(&url, &Scope::graph(FILES_SCOPE)).await?)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::parse_deck;

    fn answer(viewer: &str) -> Value {
        json!({
            "id": "item", "name": "Plans.pptx", "size": 42, "eTag": "\"{A},2\"",
            "@microsoft.graph.downloadUrl": "https://files.example/plans",
            "openWith": {"wac": {"applicationUrl": viewer, "accessToken": "not read"}},
            "sharepointIds": {"siteId": "site", "listItemUniqueId": "unique"},
            "webDavUrl": "https://files.example/dav/Plans.pptx",
        })
    }

    #[test]
    fn a_deck_opens_only_in_the_powerpoint_of_microsoft() {
        let viewer = "https://dec-powerpoint.officeapps.live.com/p/PowerPointFrame.aspx?ui=en";
        let deck = parse_deck(answer(viewer)).unwrap();
        assert_eq!((deck.size, deck.unique_id.as_str()), (42, "unique"));
        assert_eq!(deck.viewer_url, viewer);
        for other in [
            "https://officeapps.live.com.example/p/",
            "http://dec-powerpoint.officeapps.live.com/p/",
            "",
        ] {
            assert!(parse_deck(answer(other)).is_err(), "{other}");
        }
    }

    #[test]
    fn a_file_that_cannot_be_downloaded_is_no_deck() {
        let mut blocked = answer("https://dec-powerpoint.officeapps.live.com/p/");
        blocked["@microsoft.graph.downloadUrl"] = Value::Null;
        assert!(parse_deck(blocked).is_err());
    }
}
