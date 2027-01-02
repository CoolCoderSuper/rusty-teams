//! The page that draws a PowerPoint Live deck. Microsoft's own script draws the slides, as in
//! Teams web. Its service for the current slide asks for a sign-in of its own (ADR 0154).

use serde_json::json;

const TEMPLATE: &str = include_str!("deck_page.html");
/// The address in the settings of Teams web (`pptBootstrapperUrlList`).
pub const SCRIPT: &str =
    "https://res.cdn.office.net/pptlive-m/5mttl/bootstrap/ring5_3/powerpoint.live.boot.js";

pub struct DeckPage<'a> {
    pub name: &'a str,
    pub size: u64,
    pub etag: &'a str,
    pub download_url: &'a str,
    pub viewer_url: &'a str,
    pub font_catalog_url: Option<&'a str>,
    pub item_id: &'a str,
    /// New for each view of the deck.
    pub view_id: &'a str,
    /// The same for everybody who sees this share.
    pub content_id: &'a str,
    pub presents: bool,
    /// Without it everybody turns the slides for themselves.
    pub together: Option<Together<'a>>,
    /// The picture of the deck that whoever presents it has made.
    pub picture: Option<&'a str>,
    pub locale: &'a str,
    pub background: u32,
}

/// What the service needs that tells everybody the current slide.
pub struct Together<'a> {
    pub call_id: &'a str,
    pub service_url: Option<&'a str>,
    pub user_mri: &'a str,
    pub tenant_id: &'a str,
}

impl DeckPage<'_> {
    pub fn html(&self) -> String {
        let config = json!({
            "scriptUrl": SCRIPT,
            "name": self.name,
            "size": self.size,
            "etag": self.etag,
            "downloadUrl": self.download_url,
            "viewerUrl": self.viewer_url,
            "fontCatalogUrl": self.font_catalog_url,
            "itemId": self.item_id,
            "viewId": self.view_id,
            "contentId": self.content_id,
            "presents": self.presents,
            "picture": self.picture,
            "together": self.together.as_ref().map(|together| json!({
                "callId": together.call_id,
                "serviceUrl": together.service_url,
                "userMri": together.user_mri,
                "tenantId": together.tenant_id,
            })),
            "locale": self.locale,
        });
        let safe_config = config.to_string().replace('<', "\\u003c");
        TEMPLATE
            .replace("__BACKGROUND__", &format!("#{:06x}", self.background))
            .replace("__CONFIG__", &safe_config)
    }
}

#[cfg(test)]
mod tests {
    use super::DeckPage;

    #[test]
    fn the_name_of_a_file_cannot_end_the_script() {
        let html = DeckPage {
            name: "</script><script>alert(1)</script>.pptx",
            size: 1,
            etag: "",
            download_url: "https://files.example/deck",
            viewer_url: "https://viewer.example/p/",
            font_catalog_url: None,
            item_id: "item",
            view_id: "view",
            content_id: "content",
            presents: true,
            together: None,
            picture: None,
            locale: "en-us",
            background: 0x1f1f1f,
        }
        .html();
        assert_eq!(html.matches("</script>").count(), 1);
        assert!(html.contains("background: #1f1f1f"));
        assert!(!html.contains("__CONFIG__"));
    }
}
