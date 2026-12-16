use serde_json::Value;
use session::Scope;

use crate::client::Graph;
use crate::error::Result;
use crate::models::Member;
use crate::urls;

const TABS_SCOPE: &str = "TeamsTab.ReadWrite.All";
const MEMBERS_SCOPE: &str = "ChannelMember.Read.All";

fn web_url(tab: &Value) -> Option<String> {
    tab.get("webUrl")
        .and_then(Value::as_str)
        .filter(|url| url.starts_with("https://"))
        .map(str::to_owned)
}

/// App catalog ids are distinct from the user's installation ids.
fn installed_app(item: &Value) -> Option<(String, String)> {
    let app = item.get("teamsApp")?;
    let id = app.get("id")?.as_str()?.trim();
    let name = app
        .get("displayName")
        .and_then(Value::as_str)
        .or_else(|| item.pointer("/teamsAppDefinition/displayName")?.as_str())?
        .trim();
    (!id.is_empty() && !name.is_empty()).then(|| (id.to_owned(), name.to_owned()))
}

fn tab_content(
    value: &Value,
    tab: &str,
    expected_app: &str,
) -> Option<(String, String, String, String)> {
    // A channel tab ID is distinct from its Teams app catalog ID. A deep
    // link may omit the latter, but a stale picker entry must never silently
    // retarget a tab to a different app.
    let app = value.pointer("/teamsApp/id")?.as_str()?.trim();
    if tab.is_empty()
        || value["id"] != tab
        || app.is_empty()
        || (!expected_app.is_empty() && !app.eq_ignore_ascii_case(expected_app))
    {
        return None;
    }
    let config = value.get("configuration")?;
    let text = |key: &str| {
        config
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let url = text("contentUrl");
    if !url.starts_with("https://") {
        return None;
    }
    Some((
        url,
        text("entityId"),
        app.to_owned(),
        value.get("displayName")?.as_str()?.to_owned(),
    ))
}

impl Graph {
    pub async fn my_drive_web_url(&self) -> Result<Option<String>> {
        let url = format!("{}/v1.0/me/drive?$select=webUrl", session::GRAPH);
        let drive = self
            .get(&url, &Scope::graph(crate::files::FILES_SCOPE))
            .await?;
        Ok(web_url(&drive))
    }

    /// The optional profile fields requested by personal tab templates.
    pub async fn tab_profile(&self) -> Result<(String, String)> {
        let url = format!(
            "{}/v1.0/me?$select=userPrincipalName,mySite",
            session::GRAPH
        );
        let profile = self.get(&url, &Scope::graph("User.Read")).await?;
        Ok((
            profile["userPrincipalName"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            profile["mySite"].as_str().unwrap_or_default().to_owned(),
        ))
    }

    pub async fn installed_apps(&self, user_id: &str) -> Result<Vec<(String, String)>> {
        let url = format!(
            "{}/v1.0/users/{}/teamwork/installedApps?$expand=teamsApp,teamsAppDefinition",
            session::GRAPH,
            urls::segment(user_id)
        );
        let items: Vec<Value> = self
            .get_all(&url, Scope::graph("TeamsAppInstallation.ReadForUser"))
            .await?;
        Ok(items.iter().filter_map(installed_app).collect())
    }

    /// The configured app document, distinct from the link back to Teams.
    pub async fn channel_tab_content(
        &self,
        team: &str,
        channel: &str,
        tab: &str,
        expected_app: &str,
    ) -> Result<Option<(String, String, String, String)>> {
        let url = format!("{}?$expand=teamsApp", urls::channel_tab(team, channel, tab));
        let value = self.get(&url, &Scope::graph(TABS_SCOPE)).await?;
        Ok(tab_content(&value, tab, expected_app))
    }

    pub async fn channel_tab_web_url(
        &self,
        team_id: &str,
        channel_id: &str,
        tab_id: &str,
    ) -> Result<Option<String>> {
        let tab = self
            .get(
                &urls::channel_tab(team_id, channel_id, tab_id),
                &Scope::graph(TABS_SCOPE),
            )
            .await?;
        Ok(web_url(&tab))
    }

    pub async fn channel_member_count(&self, team_id: &str, channel_id: &str) -> Result<usize> {
        let members: Vec<Value> = self
            .get_all(
                &urls::channel_members(team_id, channel_id),
                Scope::graph(MEMBERS_SCOPE),
            )
            .await?;
        Ok(members.len())
    }

    pub async fn channel_member_list(
        &self,
        team_id: &str,
        channel_id: &str,
    ) -> Result<Vec<Member>> {
        self.get_all(
            &urls::channel_member_list(team_id, channel_id),
            Scope::graph(MEMBERS_SCOPE),
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn channel_tabs_only_load_configured_content() {
        let mut row = json!({"id":"tab","teamsApp":{"id":"app"}, "displayName":"Demo", "webUrl":"https://teams.microsoft.com/l/channel/id/tab", "configuration":{"entityId":"page","contentUrl":"https://app.example/page"}});
        assert!(tab_content(&row, "other", "app").is_none());
        assert!(tab_content(&row, "tab", "other").is_none());
        assert!(tab_content(&row, "tab", "").is_some());
        assert_eq!(
            tab_content(&row, "tab", "app").unwrap().0,
            "https://app.example/page"
        );
        row["configuration"]["contentUrl"] = Value::Null;
        assert!(tab_content(&row, "tab", "app").is_none());
    }

    #[test]
    fn installed_apps_use_catalog_ids_and_display_names() {
        let row = json!({"id":"installation", "teamsApp":{"id":"catalog"}, "teamsAppDefinition":{"displayName":"Recognition"}});
        assert_eq!(
            installed_app(&row),
            Some(("catalog".into(), "Recognition".into()))
        );
        assert!(installed_app(&json!({"id":"installation"})).is_none());
    }

    #[test]
    fn the_tab_deep_link_is_its_web_url() {
        let tab = json!({"id": "t1", "displayName": "Plan", "webUrl": "https://teams.microsoft.com/l/channel/19%3Ac/tab%3A%3At1?groupId=g&tenantId=t"});
        assert_eq!(
            web_url(&tab).as_deref(),
            Some("https://teams.microsoft.com/l/channel/19%3Ac/tab%3A%3At1?groupId=g&tenantId=t")
        );
    }

    #[test]
    fn a_tab_without_a_usable_web_url_has_none() {
        assert_eq!(web_url(&json!({"id": "t1"})), None);
        assert_eq!(web_url(&json!({"webUrl": "javascript:alert(1)"})), None);
    }

    #[test]
    fn the_tab_url_names_team_channel_and_tab() {
        assert_eq!(
            urls::channel_tab("team", "19:c@thread.tacv2", "tab-1"),
            "https://graph.microsoft.com/v1.0/teams/team/channels/19%3Ac%40thread.tacv2/tabs/tab-1"
        );
    }
}
