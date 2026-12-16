//! Personal installations and tab definitions use different Teams service calls.
use crate::cards::{DEFAULT_MT_REGION, parse_definitions, spaces_scope};
use crate::error::{Error, Result};
use serde_json::{Value, json};
use session::{Method, Request, Session};

fn endpoint(path: &str) -> String {
    format!("https://teams.cloud.microsoft/api/mt/{DEFAULT_MT_REGION}/beta/users/apps/{path}")
}

async fn catalog(session: &Session, request: Request) -> Result<Vec<Value>> {
    let reply = session.send(request, &spaces_scope()).await?;
    if !reply.is_success() {
        return Err(Error::UnexpectedAnswer(format!(
            "app catalog HTTP {}",
            reply.status
        )));
    }
    match reply.body {
        Value::Array(rows) => Ok(rows),
        _ => Err(Error::UnexpectedAnswer("no app catalog list".into())),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppListing {
    pub id: String,
    pub name: String,
    pub icon: Option<String>,
    pub launch: PersonalLaunch,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PersonalLaunch {
    Tab,
    Chat { bots: Vec<String>, has_tab: bool },
    Unavailable,
}

fn personal_scope(item: &Value) -> bool {
    item["scopes"].as_array().is_none_or(|scopes| {
        scopes.iter().any(|scope| {
            scope
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case("personal"))
        })
    })
}

/// The launcher and the configured page lookup must agree on eligible tabs.
pub(crate) fn desktop_personal_tab(tab: &Value) -> bool {
    personal_scope(tab)
        && tab["supportedPlatform"].as_array().is_none_or(|platforms| {
            platforms.iter().any(|p| {
                p.as_str().is_some_and(|s| {
                    s.eq_ignore_ascii_case("desktop") || s.eq_ignore_ascii_case("web")
                })
            })
        })
}

// https://learn.microsoft.com/microsoftteams/platform/tabs/how-to/create-personal-tab#reorder-tabs
// The personal bot comes first unless the manifest explicitly positions conversations.
fn personal_launch(row: &Value) -> PersonalLaunch {
    let bots: Vec<_> = row["bots"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|bot| personal_scope(bot))
        .filter_map(|bot| bot["id"].as_str().or_else(|| bot["botId"].as_str()))
        .filter(|id| !id.is_empty())
        .map(crate::cards::bot_mri)
        .collect();
    let tabs = row["staticTabs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|tab| desktop_personal_tab(tab));
    let conversation = tabs
        .clone()
        .position(|tab| tab["entityId"] == "conversations");
    let page = tabs.into_iter().position(|tab| {
        tab["contentUrl"]
            .as_str()
            .is_some_and(|url| url.starts_with("https://"))
    });
    if !bots.is_empty() && conversation.zip(page).is_none_or(|(chat, tab)| chat <= tab) {
        PersonalLaunch::Chat {
            bots,
            has_tab: page.is_some(),
        }
    } else if page.is_some() {
        PersonalLaunch::Tab
    } else {
        PersonalLaunch::Unavailable
    }
}

fn listing(row: &Value) -> Option<AppListing> {
    // Teams uses the full-color asset in the picker and the outline icon on the rail.
    let icon = ["largeImageUrl", "smallImageUrl"]
        .into_iter()
        .filter_map(|key| row[key].as_str())
        .find(|value| value.starts_with("https://"))
        .map(str::to_owned);
    Some(AppListing {
        id: row["id"].as_str()?.into(),
        name: row["name"].as_str()?.into(),
        icon,
        launch: personal_launch(row),
    })
}

// The app bar includes permanent apps and tenant-installed apps that the
// personal entitlements list omits. Only use definitions with an installed state.
fn app_bar(body: &Value) -> Vec<Value> {
    let value = &body["value"];
    let Some(groups) = value["userEntitlements"].as_object() else {
        return vec![];
    };
    let mut rows: Vec<_> = groups
        .values()
        .filter_map(Value::as_array)
        .flatten()
        .filter_map(|item| {
            if !matches!(
                item["state"].as_str(),
                Some("Installed" | "InstalledAndPermanent")
            ) {
                return None;
            }
            let id = item["id"].as_str()?;
            let row = value["definitions"]
                .get(id)
                .or_else(|| value["installedDefinitions"].get(id))?;
            (row["id"] == id && row["isMobileOnly"] != true && row["isCoreApp"] != true)
                .then_some((item["state"] != "Installed", id, row))
        })
        .collect();
    // An explicit install wins over a permanent alias, regardless of group order.
    rows.sort_unstable_by_key(|&(permanent, id, _)| (permanent, id));
    rows.into_iter().map(|(_, _, row)| row.clone()).collect()
}

async fn bar_rows(session: &Session) -> Result<Vec<Value>> {
    let req = Request::with_body(
        Method::Post,
        endpoint("aggregatedEntitlements?appbarview=userpinned"),
        json!([]),
    );
    let reply = session.send(req, &spaces_scope()).await?;
    if !reply.is_success() {
        return Err(Error::UnexpectedAnswer(format!(
            "app bar HTTP {}",
            reply.status
        )));
    }
    Ok(app_bar(&reply.body))
}

pub async fn installed(session: &Session) -> Result<Vec<AppListing>> {
    // The launcher uses the aggregate view. Personal entitlements are a
    // smaller set used for tab lookup, with no app-bar visibility states.
    let rows = bar_rows(session).await?;
    let apps: Vec<_> = rows.iter().filter_map(listing).collect();
    if apps.is_empty() || apps.len() != rows.len() {
        return Err(Error::UnexpectedAnswer("incomplete app bar".into()));
    }
    Ok(apps)
}

async fn personal(session: &Session) -> Result<Vec<AppListing>> {
    let rows = catalog(session, Request::get(endpoint("entitlements"))).await?;
    Ok(rows.iter().filter_map(listing).collect())
}

pub struct PersonalTab {
    pub app_id: String,
    pub title: String,
    pub entity: String,
    pub url: String,
    pub resource: Option<String>,
    /// Catalog flags, never inferred from a name or a deep link.
    pub microsoft_full_trust: bool,
    pub personal_drive: bool,
    pub site_resource: bool,
    pub nested_auth: Option<Value>,
}

pub async fn personal_tab(
    session: &Session,
    app_id: &str,
    entity: Option<&str>,
) -> Result<Option<PersonalTab>> {
    let Some(row) = definition(session, app_id).await? else {
        return Ok(None);
    };
    if let Some(tab) = select(std::slice::from_ref(&row), app_id, entity) {
        return Ok(Some(tab));
    }
    // An installed static page may have no matching dialog navigation domain.
    // Require the exact same page in the current service definition. This
    // authorizes only the initial page, never SSO or a caller-supplied URL.
    let pages = catalog(
        session,
        Request::with_body(
            Method::Post,
            endpoint("batchedDefinitions"),
            json!([app_id]),
        ),
    )
    .await?;
    Ok(confirmed_static_page(&row, &pages, entity))
}

fn confirmed_static_page(
    installed: &Value,
    pages: &[Value],
    entity: Option<&str>,
) -> Option<PersonalTab> {
    let app = parse_definitions(std::slice::from_ref(installed)).pop()?;
    let current = parse_definitions(pages)
        .into_iter()
        .find(|p| p.app_id == app.app_id)?;
    let (id, raw) = app
        .personal_tabs
        .iter()
        .find(|(id, _)| entity.is_none_or(|wanted| wanted == id))?;
    if !current
        .personal_tabs
        .iter()
        .any(|(key, url)| key == id && url == raw)
    {
        return None;
    }
    let url = url::Url::parse(raw).ok()?;
    let domain = url.domain()?;
    if url.scheme() != "https"
        || !domain.contains('.')
        || domain.contains(['{', '}'])
        || domain.ends_with(".localhost")
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || matches!(domain, "teams.microsoft.com" | "teams.cloud.microsoft")
    {
        return None;
    }
    Some(PersonalTab {
        app_id: app.app_id,
        title: app.name,
        entity: id.clone(),
        url: raw.clone(),
        resource: None,
        microsoft_full_trust: false,
        personal_drive: false,
        site_resource: false,
        nested_auth: None,
    })
}

async fn definition(session: &Session, app_id: &str) -> Result<Option<Value>> {
    let installed = personal(session).await.unwrap_or_default();
    let Some(AppListing { id, .. }) = installed
        .iter()
        .find(|app| app.id.eq_ignore_ascii_case(app_id))
    else {
        return Ok(bar_rows(session).await?.into_iter().find(|row| {
            row["id"]
                .as_str()
                .is_some_and(|id| id.eq_ignore_ascii_case(app_id))
        }));
    };
    let rows = catalog(
        session,
        Request::with_body(Method::Post, endpoint("batchedDefinitions"), json!([id])),
    )
    .await?;
    Ok(rows.into_iter().find(|row| {
        row["id"]
            .as_str()
            .is_some_and(|v| v.eq_ignore_ascii_case(id))
    }))
}

fn select(rows: &[Value], id: &str, entity: Option<&str>) -> Option<PersonalTab> {
    let row = rows.iter().find(|row| {
        row["id"]
            .as_str()
            .is_some_and(|v| v.eq_ignore_ascii_case(id))
    })?;
    let app = parse_definitions(std::slice::from_ref(row)).pop()?;
    // A templated authority is never a token audience. Only resolve the
    // personal file browser against the signed-in user's Graph drive.
    let drive = |url: &str| {
        row["isMicrosoftOwned"] == true
            && app
                .valid_domains
                .iter()
                .any(|d| d.eq_ignore_ascii_case("{mySiteDomain}"))
            && url.split(['?', '#']).next()
                == Some("https://{mySiteDomain}{mySitePath}/_layouts/15/filebrowser.aspx")
    };
    let site = |url: &str| {
        row["isMicrosoftOwned"] == true
            && row["isFullTrust"] == true
            && row["webApplicationInfo"]["resource"] == "https://{teamSiteDomain}"
            && url.starts_with("https://{teamSiteDomain}/")
            && row["webApplicationInfo"]["nestedAppAuthInfo"]
                .as_array()
                .is_some_and(|entries| {
                    entries
                        .iter()
                        .any(|e| e["redirectUri"] == "brk-multihub://{teamSiteDomain}")
                })
    };
    let (page, url) = app.personal_tabs.iter().find(|(page, url)| {
        entity.is_none_or(|wanted| wanted == page)
            && (drive(url) || site(url) || app.allows_task_url(url))
    })?;
    let personal_drive = drive(url);
    let resource = if personal_drive || site(url) {
        None
    } else {
        let parsed = url::Url::parse(url).ok()?;
        if parsed.port().is_some() || !parsed.username().is_empty() || parsed.password().is_some() {
            return None;
        }
        verified_app(row, url).and_then(|app| app.web_application_resource)
    };
    let (microsoft_full_trust, nested_auth) =
        tab_registration(row, &app, url, personal_drive, site(url));
    Some(PersonalTab {
        personal_drive,
        nested_auth,
        site_resource: row["webApplicationInfo"]["resource"] == "https://{teamSiteDomain}",
        microsoft_full_trust,
        app_id: app.app_id,
        title: app.name,
        entity: page.clone(),
        url: url.clone(),
        resource,
    })
}

fn tab_registration(
    row: &Value,
    app: &crate::ChatApp,
    url: &str,
    personal_drive: bool,
    site: bool,
) -> (bool, Option<Value>) {
    // Only forward nested app declarations from the installed definition
    // when the registered resource exactly identifies this trusted origin.
    let microsoft_full_trust = row["isMicrosoftOwned"] == true
        && row["isFullTrust"] == true
        && !app.valid_domains.is_empty();
    let origin_resource = microsoft_full_trust
        && row["webApplicationInfo"]["id"]
            .as_str()
            .is_some_and(|v| uuid::Uuid::parse_str(v).is_ok())
        && url::Url::parse(url).is_ok_and(|parsed| {
            let origin = parsed.origin().ascii_serialization();
            parsed.scheme() == "https"
                && row["webApplicationInfo"]["resource"]
                    .as_str()
                    .is_some_and(|r| r.strip_suffix('/').unwrap_or(r) == origin)
        });
    // Nested app auth registers the tab's redirect separately from the
    // legacy webApplicationInfo.resource. Never use this to grant legacy SSO.
    let registered_redirect = row["isMicrosoftOwned"] == true
        && !app.valid_domains.is_empty()
        && !personal_drive
        && session::trusted_url::trusted_https_url(url, &session::trusted_url::MICROSOFT_HOSTS)
            .is_some_and(|parsed| {
                let redirect = format!("brk-multihub://{}", parsed.host_str().unwrap_or_default());
                row["webApplicationInfo"]["nestedAppAuthInfo"]
                    .as_array()
                    .is_some_and(|entries| {
                        entries.iter().any(|entry| entry["redirectUri"] == redirect)
                    })
            });
    // nestedAppAuthInfo lists prefetches, not every app using MSAL.
    // A Microsoft-owned tab with just an Entra client needs a verified,
    // exact first-party host before it can negotiate on-demand auth.
    let info = &row["webApplicationInfo"];
    let on_demand = row["isMicrosoftOwned"] == true
        && info["nestedAppAuthInfo"].is_null()
        && info["resource"].is_null()
        && info["id"]
            .as_str()
            .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok())
        && session::trusted_url::trusted_https_url(
            url,
            &[session::trusted_url::HostRule::Domain("cloud.microsoft")],
        )
        .and_then(|url| url.domain().map(str::to_owned))
        .is_some_and(|host| {
            app.valid_domains
                .iter()
                .any(|d| d.eq_ignore_ascii_case(&host))
        });
    let nested_auth = (on_demand
        || ((origin_resource || registered_redirect || site)
            && info["nestedAppAuthInfo"].is_array()))
    .then(|| info.clone());
    (microsoft_full_trust, nested_auth)
}

pub struct ChannelRegistration {
    pub resource: Option<String>,
    pub microsoft_full_trust: bool,
    pub nested_auth: Option<Value>,
}

/// Graph supplies the installed channel tab and its catalog ID. Channel-only
/// applications need not appear among the user's personal installations.
pub async fn channel_registration(
    session: &Session,
    app_id: &str,
    url: &str,
) -> Result<Option<ChannelRegistration>> {
    let rows = catalog(
        session,
        Request::with_body(
            Method::Post,
            endpoint("batchedDefinitions"),
            json!([app_id]),
        ),
    )
    .await?;
    Ok(configured_registration(&rows, app_id, url))
}

fn configured_registration(rows: &[Value], app_id: &str, url: &str) -> Option<ChannelRegistration> {
    let row = rows.iter().find(|row| {
        row["id"]
            .as_str()
            .is_some_and(|id| id.eq_ignore_ascii_case(app_id))
    })?;
    let app = verified_app(row, url)?;
    let (microsoft_full_trust, nested_auth) = tab_registration(row, &app, url, false, false);
    Some(ChannelRegistration {
        resource: app.web_application_resource,
        microsoft_full_trust,
        nested_auth,
    })
}

/// Generic task links have no original message or trusted submission target.
pub async fn verified_task_app(
    session: &Session,
    id: &str,
    url: &str,
) -> Result<Option<crate::ChatApp>> {
    Ok(definition(session, id)
        .await?
        .as_ref()
        .and_then(|row| verified_app(row, url)))
}

/// A task link can name any URL and bot. Bind both to the installed definition
/// and the original message sender before the dialog receives any app context.
pub async fn task_app(
    session: &Session,
    id: &str,
    sender: &str,
    bot: &str,
    url: &str,
) -> Result<Option<crate::ChatApp>> {
    let Some(row) = definition(session, id).await? else {
        return Ok(None);
    };
    Ok(task_source(&row, sender, bot, url))
}

fn task_source(row: &Value, sender: &str, bot: &str, url: &str) -> Option<crate::ChatApp> {
    let app = verified_app(row, url)?;
    if bot.is_empty() {
        return (!sender.is_empty()
            && (sender.eq_ignore_ascii_case(&app.app_id) || app.has_bot(sender)))
        .then_some(app);
    }
    if !app.has_bot(bot)
        || !(sender.eq_ignore_ascii_case(&app.app_id)
            || crate::cards::bot_guid(sender).eq_ignore_ascii_case(crate::cards::bot_guid(bot)))
    {
        return None;
    }
    Some(app)
}

fn verified_app(row: &Value, url: &str) -> Option<crate::ChatApp> {
    let mut app = parse_definitions(std::slice::from_ref(row)).pop()?;
    if app.valid_domains.is_empty() || !app.allows_task_url(url) {
        return None;
    }
    let parsed = url::Url::parse(url).ok()?;
    let host = parsed.host_str()?;
    if parsed.port().is_some() || !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    // Never derive an SSO audience from the deep link, the iframe or a channel setting.
    // Require the installed manifest to bind this exact HTTPS host to its Entra client.
    let resource = app.web_application_resource.take().filter(|resource| {
        let Some(client) = row
            .pointer("/webApplicationInfo/id")
            .and_then(Value::as_str)
        else {
            return false;
        };
        !app.valid_domains.is_empty()
            && uuid::Uuid::parse_str(client).is_ok()
            && (resource == &format!("api://{host}/{client}")
                || resource
                    .strip_prefix(&format!("api://{host}/botid-"))
                    .is_some_and(|bot| uuid::Uuid::parse_str(bot).is_ok() && app.has_bot(bot)))
    });
    if matches!(host, "teams.microsoft.com" | "teams.cloud.microsoft") {
        return None;
    }
    app.web_application_resource = resource;
    Some(app)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_bar_joins_installed_ids_and_filters_non_desktop_entries() {
        let rows = app_bar(&json!({"value":{"definitions":{
            "a":{"id":"a"},"b":{"id":"b","isMobileOnly":true},"c":{"id":"c"},"d":{"id":"d"},
            "e":{"id":"e"},"f":{"id":"wrong"}},
            "installedDefinitions":{"g":{"id":"g"}},
            "userEntitlements":{"scope":[
            {"id":"a","state":"InstalledAndPermanent"},{"id":"b","state":"Installed"},
            {"id":"c","state":"InstalledAndHidden"},{"id":"d","state":"PreConsented"},
            {"id":"e","state":"InstalledAndDeprecated"},{"id":"f","state":"Installed"},{"id":"g","state":"Installed"}]}}}));
        assert_eq!(rows, vec![json!({"id":"g"}), json!({"id":"a"})]);
    }

    #[test]
    fn app_bar_order_does_not_depend_on_entitlement_order() {
        let mut body = json!({"value":{"definitions":{
            "a":{"id":"a","name":"Demo"},"z":{"id":"z","name":"Demo"},"b":{"id":"b","name":"Demo"}},
            "userEntitlements":{"scope":[
                {"id":"a","state":"InstalledAndPermanent"},
                {"id":"z","state":"Installed"},
                {"id":"b","state":"Installed"}]}}});
        let expected = app_bar(&body);
        assert_eq!(expected[0]["id"], "b");
        body["value"]["userEntitlements"]["scope"]
            .as_array_mut()
            .unwrap()
            .reverse();
        assert_eq!(app_bar(&body), expected);
    }

    #[test]
    fn manifest_order_selects_chat_or_tab_without_using_a_display_name() {
        let mut row = json!({"bots":[{"id":"first","scopes":["Personal"]},{"id":"other","scopes":["team"]}],
            "staticTabs":[{"entityId":"home","contentUrl":"https://app.example/home","scopes":["personal"]}]});
        let chat = PersonalLaunch::Chat {
            bots: vec!["28:first".into()],
            has_tab: true,
        };
        assert_eq!(
            personal_launch(&json!({"bots":[{"id":"first"}]})),
            PersonalLaunch::Chat {
                bots: vec!["28:first".into()],
                has_tab: false
            }
        );
        assert_eq!(personal_launch(&row), chat);
        row["staticTabs"]
            .as_array_mut()
            .unwrap()
            .push(json!({"entityId":"conversations"}));
        assert_eq!(personal_launch(&row), PersonalLaunch::Tab);
        row["staticTabs"].as_array_mut().unwrap().reverse();
        assert_eq!(personal_launch(&row), chat);
        row["bots"][0]["scopes"] = json!(["GroupChat"]);
        assert_eq!(personal_launch(&row), PersonalLaunch::Tab);
        row["staticTabs"][1]["supportedPlatform"] = json!(["Mobile"]);
        assert_eq!(personal_launch(&row), PersonalLaunch::Unavailable);
    }

    #[test]
    fn installed_static_page_needs_exact_confirmation_without_dialog_permissions() {
        let row = json!({"id":"demo","name":"Sample","validDomains":["dialogs.example"],
            "isMicrosoftOwned":true,"isFullTrust":true,"staticTabs":[{"entityId":"page","contentUrl":"https://app.example/home"}]});
        let mut current = row.clone();
        let tab = confirmed_static_page(&row, std::slice::from_ref(&current), None).unwrap();
        assert!(!tab.microsoft_full_trust && tab.resource.is_none() && tab.nested_auth.is_none());
        assert!(
            confirmed_static_page(&row, std::slice::from_ref(&current), Some("unknown")).is_none()
        );
        current["staticTabs"][0]["contentUrl"] = json!("https://app.example/different");
        assert!(confirmed_static_page(&row, &[current], None).is_none());
        for bad in [
            "http://app.example",
            "https://user@app.example",
            "https://127.0.0.1",
            "https://{host}/app",
        ] {
            let mut entry = row.clone();
            entry["staticTabs"][0]["contentUrl"] = json!(bad);
            assert!(confirmed_static_page(&entry, std::slice::from_ref(&entry), None).is_none());
        }
    }

    #[test]
    fn desktop_lookup_skips_mobile_and_channel_pages_even_on_direct_links() {
        let rows = [
            json!({"id":"demo","name":"Sample","validDomains":["app.example"],
            "staticTabs":[
              {"entityId":"phone","contentUrl":"https://app.example/mobile","supportedPlatform":["mobile"]},
              {"entityId":"team","contentUrl":"https://app.example/team","scopes":["team"]},
              {"entityId":"main","contentUrl":"https://app.example/home","supportedPlatform":["Web"]}
            ]}),
        ];
        assert_eq!(personal_launch(&rows[0]), PersonalLaunch::Tab);
        assert_eq!(select(&rows, "demo", None).unwrap().entity, "main");
        assert!(select(&rows, "demo", Some("phone")).is_none());
        assert!(select(&rows, "demo", Some("team")).is_none());
    }

    #[test]
    fn picker_prefers_color_icon_and_keeps_apps_without_images() {
        let mut row = json!({"id":"demo","name":"Demo","largeImageUrl":"https://cdn.example/color.png","smallImageUrl":"https://cdn.example/outline.png"});
        assert_eq!(
            listing(&row).unwrap().icon,
            Some("https://cdn.example/color.png".into())
        );
        row["largeImageUrl"] = json!("file:///local");
        assert_eq!(
            listing(&row).unwrap().icon,
            Some("https://cdn.example/outline.png".into())
        );
        row["smallImageUrl"] = Value::Null;
        assert_eq!(listing(&row).unwrap().icon, None);
    }

    #[test]
    fn personal_site_requires_a_trusted_template() {
        let mut rows = [
            json!({"id":"demo","name":"Demo","validDomains":["{mySiteDomain}"],
            "staticTabs":[{"entityId":"home","contentUrl":"https://{mySiteDomain}{mySitePath}/_layouts/15/filebrowser.aspx?source={theme}","scopes":["personal"]}]}),
        ];
        assert!(select(&rows, "demo", None).is_none());
        rows[0]["isMicrosoftOwned"] = json!(true);
        let tab = select(&rows, "demo", None).unwrap();
        assert!(tab.personal_drive && tab.resource.is_none());
        rows[0]["validDomains"] = json!(["other.example"]);
        assert!(select(&rows, "demo", None).is_none());
    }

    #[test]
    fn site_authority_requires_matching_registration() {
        let mut rows = [
            json!({"id":"demo","name":"Demo","validDomains":["*.sharepoint.com"],"isMicrosoftOwned":true,"isFullTrust":true,
          "webApplicationInfo":{"resource":"https://{teamSiteDomain}","nestedAppAuthInfo":[{"redirectUri":"brk-multihub://{teamSiteDomain}"}]},
          "staticTabs":[{"entityId":"home","contentUrl":"https://{teamSiteDomain}/home"}]}),
        ];
        let tab = select(&rows, "demo", None).unwrap();
        assert!(tab.nested_auth.is_some() && tab.resource.is_none());
        rows[0]["isMicrosoftOwned"] = json!(false);
        assert!(select(&rows, "demo", None).is_none());
        rows[0]["isMicrosoftOwned"] = json!(true);
        rows[0]["staticTabs"][0]["contentUrl"] =
            json!("https://{teamSiteDomain}.outside.example/home");
        assert!(select(&rows, "demo", None).is_none());
    }

    #[test]
    fn first_party_origin_resource_never_grants_a_local_token() {
        let mut rows = [
            json!({"id":"example","name":"Sample","isMicrosoftOwned":true,"isFullTrust":true,
            "validDomains":["sample.cloud.microsoft"],
            "staticTabs":[{"entityId":"home","contentUrl":"https://sample.cloud.microsoft/chat","scopes":["personal"]}],
            "webApplicationInfo":{"id":"00000000-0000-4000-8000-000000000001","resource":"https://sample.cloud.microsoft/","nestedAppAuthInfo":[]}}),
        ];
        let tab = select(&rows, "example", None).unwrap();
        assert!(tab.nested_auth.is_some() && !tab.site_resource && tab.resource.is_none());
        rows[0]["isFullTrust"] = json!(false);
        assert!(
            select(&rows, "example", None)
                .unwrap()
                .nested_auth
                .is_none()
        );
        rows[0]["isFullTrust"] = json!(true);
        for bad in [
            "https://other.cloud.microsoft",
            "https://sample.cloud.microsoft/path",
            "https://sample.cloud.microsoft.evil.example",
            "http://sample.cloud.microsoft",
        ] {
            rows[0]["webApplicationInfo"]["resource"] = json!(bad);
            assert!(
                select(&rows, "example", None)
                    .unwrap()
                    .nested_auth
                    .is_none()
            );
        }
    }

    #[test]
    fn nested_app_without_prefetch_requires_a_verified_installed_origin() {
        let mut rows = [json!({"id":"demo","name":"Example","isMicrosoftOwned":true,
            "validDomains":["demo.cloud.microsoft"],
            "staticTabs":[{"entityId":"home","contentUrl":"https://demo.cloud.microsoft/"}],
            "webApplicationInfo":{"id":"00000000-0000-4000-8000-000000000001"}})];
        let tab = select(&rows, "demo", None).unwrap();
        assert!(tab.nested_auth.is_some() && !tab.microsoft_full_trust && tab.resource.is_none());
        rows[0]["isMicrosoftOwned"] = json!(false);
        assert!(select(&rows, "demo", None).unwrap().nested_auth.is_none());
        rows[0]["isMicrosoftOwned"] = json!(true);
        rows[0]["validDomains"] = json!(["*.cloud.microsoft"]);
        assert!(select(&rows, "demo", None).unwrap().nested_auth.is_none());
        rows[0]["validDomains"] = json!(["demo.cloud.microsoft"]);
        rows[0]["webApplicationInfo"]["nestedAppAuthInfo"] = json!([]);
        assert!(select(&rows, "demo", None).unwrap().nested_auth.is_none());
    }

    #[test]
    fn nested_registration_is_independent_of_broad_profile_trust() {
        let mut rows = [json!({"id":"example","name":"Demo","isMicrosoftOwned":true,
            "validDomains":["sample.cloud.microsoft"],
            "staticTabs":[{"entityId":"home","contentUrl":"https://sample.cloud.microsoft/tab"}],
            "webApplicationInfo":{"id":"00000000-0000-4000-8000-000000000001","resource":"https://service.office.com",
            "nestedAppAuthInfo":[{"redirectUri":"brk-multihub://sample.cloud.microsoft","scopes":["https://service.office.com/.default"]}]}})];
        let tab = select(&rows, "example", None).unwrap();
        assert!(tab.nested_auth.is_some() && !tab.microsoft_full_trust && tab.resource.is_none());
        rows[0]["isMicrosoftOwned"] = json!(false);
        assert!(
            select(&rows, "example", None)
                .unwrap()
                .nested_auth
                .is_none()
        );
        rows[0]["isMicrosoftOwned"] = json!(true);
        rows[0]["webApplicationInfo"]["nestedAppAuthInfo"][0]["redirectUri"] =
            json!("brk-multihub://other.cloud.microsoft");
        assert!(
            select(&rows, "example", None)
                .unwrap()
                .nested_auth
                .is_none()
        );
    }

    #[test]
    fn installed_manifest_selects_only_the_requested_personal_page() {
        let row = json!({"id":"demo","name":"Demo","validDomains":["app.example"],
            "staticTabs":[{"entityId":"other","contentUrl":"https://app.example/team","scopes":["team"]},
                          {"entityId":"home","contentUrl":"https://app.example/home","scopes":["personal"]},
                          {"entityId":"outside","contentUrl":"https://bad.example/","scopes":["personal"]}]});
        let rows = [row];
        assert_eq!(select(&rows, "demo", None).unwrap().entity, "home");
        assert!(!select(&rows, "demo", None).unwrap().microsoft_full_trust);
        let mut trusted = rows.clone();
        trusted[0]["isMicrosoftOwned"] = json!(true);
        assert!(!select(&trusted, "demo", None).unwrap().microsoft_full_trust);
        trusted[0]["isFullTrust"] = json!(true);
        assert!(select(&trusted, "demo", None).unwrap().microsoft_full_trust);
        assert!(select(&rows, "demo", Some("outside")).is_none());
        assert!(select(&rows, "demo", Some("other")).is_none());
        assert!(select(&rows, "other", None).is_none());
    }

    #[test]
    fn configured_channels_require_matching_catalog_identity_and_origin() {
        let client = "10000000-0000-4000-8000-000000000001";
        let resource = format!("api://app.example/{client}");
        let mut rows = [
            json!({"id":"app","name":"Demo","validDomains":["app.example"],"webApplicationInfo":{"id":client,"resource":resource}}),
        ];
        let url = "https://app.example/channel?team={groupId}";
        assert!(configured_registration(&[], "app", url).is_none());
        assert!(configured_registration(&rows, "other", url).is_none());
        for bad in [
            "https://elsewhere.example/",
            "http://app.example/",
            "https://app.example:444/",
            "https://user@app.example/",
        ] {
            assert!(configured_registration(&rows, "app", bad).is_none());
        }
        assert_eq!(
            configured_registration(&rows, "app", url).unwrap().resource,
            Some(resource)
        );
        rows[0]["webApplicationInfo"]["resource"] = json!("api://elsewhere.example/invalid");
        assert!(
            configured_registration(&rows, "app", url)
                .unwrap()
                .resource
                .is_none()
        );
        rows[0]["validDomains"] = json!([]);
        assert!(configured_registration(&rows, "app", url).is_none());
    }

    #[test]
    fn botless_tasks_require_an_installed_sender_and_domain() {
        let row =
            json!({"id":"app","name":"Demo","bots":[{"id":"bot"}],"validDomains":["app.example"]});
        let url = "https://app.example/form";
        assert!(task_source(&row, "app", "", url).is_some());
        assert!(task_source(&row, "bot", "", url).is_some());
        assert!(task_source(&row, "other", "", url).is_none());
        assert!(task_source(&row, "app", "", "https://elsewhere.example/form").is_none());
    }

    #[test]
    fn task_links_require_the_sending_bot_and_installed_host() {
        let row =
            json!({"id":"demo","name":"Demo","validDomains":["app.example"],"bots":[{"id":"bot"}]});
        let url = "https://app.example/dialog";
        assert!(task_source(&row, "bot", "bot", url).is_some());
        assert!(task_source(&row, "person", "bot", url).is_none());
        assert!(task_source(&row, "bot", "other", url).is_none());
        for bad in [
            "https://evil.example",
            "https://app.example:8888",
            "http://app.example",
            "https://bad@app.example",
        ] {
            assert!(task_source(&row, "bot", "bot", bad).is_none());
        }
    }

    #[test]
    fn bot_resource_must_bind_both_tab_host_and_installed_bot() {
        let bot = "10000000-0000-4000-8000-000000000001";
        let resource = format!("api://app.example/botid-{bot}");
        let mut rows = [
            json!({"id":"demo","name":"Sample","validDomains":["app.example"],
            "staticTabs":[{"entityId":"home","contentUrl":"https://app.example/page"}],
            "bots":[{"id":bot}],"webApplicationInfo":{"id":"20000000-0000-4000-8000-000000000002","resource":resource}}),
        ];
        assert_eq!(
            select(&rows, "demo", None).unwrap().resource.as_deref(),
            Some(resource.as_str())
        );
        rows[0]["webApplicationInfo"]["resource"] =
            json!(format!("api://other.example/botid-{bot}"));
        assert!(select(&rows, "demo", None).unwrap().resource.is_none());
        rows[0]["webApplicationInfo"]["resource"] = json!(resource);
        rows[0]["bots"] = json!([]);
        assert!(select(&rows, "demo", None).unwrap().resource.is_none());
    }

    #[test]
    fn tab_resource_must_match_client_and_origin() {
        let id = "00000000-0000-4000-8000-000000000001";
        let mut rows = [
            json!({"id":"demo","name":"Demo","validDomains":["app.example"],
            "staticTabs":[{"entityId":"home","contentUrl":"https://app.example/home"}],
            "webApplicationInfo":{"id":id,"resource":format!("api://app.example/{id}")}}),
        ];
        assert!(select(&rows, "demo", None).unwrap().resource.is_some());
        for invalid in [
            "https://graph.microsoft.com",
            "api://other.example/00000000-0000-4000-8000-000000000001",
            "api://app.example/another",
        ] {
            rows[0]["webApplicationInfo"]["resource"] = json!(invalid);
            assert!(select(&rows, "demo", None).unwrap().resource.is_none());
        }
    }
}
