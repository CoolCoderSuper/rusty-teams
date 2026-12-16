use super::sdk::{self, HostContext};
use percent_encoding::{NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use serde_json::json;
use url::Url;

#[derive(Debug, PartialEq)]
pub enum Target {
    Personal(String, Option<String>),
    Channel(String, String),
    Task(String),
}

pub fn target(link: &str) -> Option<Target> {
    let url = Url::parse(&crate::open_link::teams_app_url(link)?).ok()?;
    let segments = url
        .path_segments()?
        .filter(|segment| !segment.is_empty())
        .map(|part| {
            percent_decode_str(part)
                .decode_utf8()
                .ok()
                .map(|s| s.into_owned())
        })
        .collect::<Option<Vec<_>>>()?;
    match segments.as_slice() {
        [_, kind, id] if kind == "task" => Some(Target::Task(id.clone())),
        [_, kind, id] if kind == "app" => Some(Target::Personal(id.clone(), None)),
        [_, kind, id, page] if kind == "entity" => {
            Some(Target::Personal(id.clone(), Some(page.clone())))
        }
        [_, kind, id, tab] if kind == "channel" => Some(Target::Channel(
            id.clone(),
            tab.strip_prefix("tab::")?.to_owned(),
        )),
        _ => None,
    }
}

fn link_context(link: &str) -> Option<serde_json::Value> {
    let url = Url::parse(&crate::open_link::teams_app_url(link)?).ok()?;
    let (_, raw) = url.query_pairs().find(|(key, _)| key == "context")?;
    serde_json::from_str(&raw).ok()
}

pub fn sub_page_id(link: &str) -> Option<String> {
    let context = link_context(link)?;
    context
        .get("subEntityId")
        .or_else(|| context.get("subPageId"))?
        .as_str()
        .map(str::to_owned)
}

// Build only catalog routes. The caller's webUrl must never become a launch URL.
fn page_link(app: &str, params: Option<&serde_json::Value>) -> Option<String> {
    let valid = |v: &str| {
        !v.trim().is_empty()
            && !matches!(v, "." | "..")
            && !v.contains(['/', '\\'])
            && !v.chars().any(char::is_control)
    };
    if !valid(app) {
        return None;
    }
    let mut url = Url::parse("https://teams.microsoft.com/l").ok()?;
    if let Some(params) = params {
        let page = params
            .get("pageId")
            .or_else(|| params.get("entityId"))?
            .as_str()?;
        if !valid(page) || !params["channelId"].is_null() || !params["chatId"].is_null() {
            return None;
        }
        url.path_segments_mut().ok()?.extend(["entity", app, page]);
        if let Some(sub) = params
            .get("subPageId")
            .or_else(|| params.get("subEntityId"))
            .filter(|v| !v.is_null())
        {
            url.query_pairs_mut()
                .append_pair("context", &json!({"subEntityId":sub.as_str()?}).to_string());
        }
    } else {
        url.path_segments_mut().ok()?.extend(["app", app]);
    }
    crate::open_link::teams_app_url(url.as_str())
}

/// The content frame can ask the system browser to open a web link. Only
/// Teams app links are eligible for navigation in the authenticated pane.
pub fn external_url(raw: &str) -> Option<String> {
    if crate::open_link::teams_app_url(raw).is_some() {
        return None;
    }
    let url = Url::parse(raw).ok()?;
    (matches!(url.scheme(), "https" | "http")
        && url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none())
    .then(|| url.to_string())
}

pub struct TaskLink {
    pub app: String,
    pub bot: String,
    pub url: String,
    pub title: Option<String>,
    pub width: u32,
    pub height: u32,
}

pub fn task_link(raw: &str) -> Option<TaskLink> {
    let Target::Task(app) = target(raw)? else {
        return None;
    };
    let link = Url::parse(raw).ok()?;
    let param = |name: &str| {
        link.query_pairs()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.into_owned())
            .filter(|v| !v.is_empty())
    };
    let dimension = |name: &str, small, medium, large| match param(name).as_deref() {
        Some("small") => small,
        Some("large") => large,
        Some(value) => value.parse::<u32>().unwrap_or(medium).clamp(240, 1200),
        None => medium,
    };
    let url = param("url")?;
    if !url.starts_with("https://") || external_url(&url).is_none() {
        return None;
    }
    Some(TaskLink {
        app,
        bot: param("completionBotId").unwrap_or_default(),
        url,
        title: param("title"),
        width: dimension("width", 420, 600, 920),
        height: dimension("height", 330, 530, 720),
    })
}

// Microsoft 365 web application, published in the Teams SSO client ID table.
// https://learn.microsoft.com/microsoftteams/platform/bots/how-to/authentication/bot-sso-register-aad
const OFFICE_HOME: &str = "4765445b-32c6-49b0-83e6-1d93765276ca";

/// A user-selected web alternative after a tab reports initialization failure.
pub struct OfficeLaunch(Url);

impl OfficeLaunch {
    pub fn from_manifest(tab: &chatsvc::app_catalog::PersonalTab) -> Option<Self> {
        if !tab.microsoft_full_trust {
            return None;
        }
        Self::from_url(&tab.url)
    }

    fn from_url(raw: &str) -> Option<Self> {
        let mut url = Url::parse(raw).ok()?;
        if url.origin().ascii_serialization() != "https://m365.cloud.microsoft"
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return None;
        }
        let slug = url
            .path()
            .strip_prefix("/launch/")?
            .trim_end_matches('/')
            .strip_suffix("/officeunihost/teams")?;
        if slug.is_empty() || !slug.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-') {
            return None;
        }
        url.set_path(&format!("/launch/{slug}"));
        url.set_query(None);
        url.set_fragment(None);
        url.query_pairs_mut().append_pair("auth", "2");
        Some(Self(url))
    }

    pub fn with_account(mut self, principal: Option<&str>) -> Self {
        if let Some(hint) = principal.filter(|s| !s.is_empty()) {
            self.0.query_pairs_mut().append_pair("login_hint", hint);
        }
        self
    }

    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

/// A nested tab can only request the precise scopes registered for its origin.
/// Neither the application ID nor the redirect comes from a frame message.
pub struct PageAuth {
    page_url: String,
    origin: String,
    nested: Option<serde_json::Value>,
    resources: Vec<String>,
    registrations: Vec<(String, String)>,
    legacy_origin: bool,
}

fn guid_resource(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                c == b'-'
            } else {
                c.is_ascii_hexdigit()
            }
        })
}

impl PageAuth {
    pub fn from_registration(info: &serde_json::Value, content_url: &str) -> Option<Self> {
        if !guid_resource(info["id"].as_str()?) {
            return None;
        }
        let url = session::trusted_url::trusted_https_url(
            content_url,
            &session::trusted_url::MICROSOFT_HOSTS,
        )?;
        let origin = url.origin().ascii_serialization();
        let legacy_origin = info["resource"]
            .as_str()
            .is_some_and(|r| r.trim_end_matches('/') == origin);
        let redirect = format!("brk-multihub://{}", url.host_str()?);
        let mut registrations = Vec::new();
        let on_demand = info["nestedAppAuthInfo"].is_null()
            && info["resource"].is_null()
            && url.host_str()?.ends_with(".cloud.microsoft");
        for entry in info["nestedAppAuthInfo"].as_array().into_iter().flatten() {
            if entry["redirectUri"] != redirect {
                continue;
            }
            // Each redirect may register several independent Entra clients.
            // Keep the client and audience together across the entire lookup.
            let Some(client) = entry
                .get("clientId")
                .unwrap_or(&info["id"])
                .as_str()
                .filter(|id| guid_resource(id))
            else {
                continue;
            };
            for value in entry["scopes"].as_array().into_iter().flatten() {
                let Some(base) = value.as_str().and_then(|s| s.strip_suffix("/.default")) else {
                    continue;
                };
                if guid_resource(base) {
                    registrations.push((client.to_owned(), base.to_ascii_lowercase()));
                    continue;
                }
                let Some(target) = session::trusted_url::trusted_https_url(
                    base,
                    &session::trusted_url::MICROSOFT_HOSTS,
                ) else {
                    continue;
                };
                if target.query().is_none()
                    && target.fragment().is_none()
                    && target.as_str().trim_end_matches('/') == base.trim_end_matches('/')
                {
                    registrations.push((client.to_owned(), base.trim_end_matches('/').to_owned()));
                }
            }
        }
        if registrations.is_empty() && !on_demand {
            return None;
        }
        Some(Self {
            page_url: content_url.into(),
            origin,
            nested: Some(json!({"clientId":info["id"],"redirectUri":redirect,
                "brokerRedirectUri":format!("{}/v2/authv2",sdk::HOST_ORIGIN)})),
            resources: registrations
                .iter()
                .filter(|(id, _)| info["id"] == *id)
                .map(|(_, r)| r.clone())
                .collect(),
            registrations,
            legacy_origin,
        })
    }

    // TeamsJS serializes the MSAL envelope in data, not in args.
    fn bridge(&self, request: &serde_json::Value, context: &HostContext) -> Option<String> {
        let nested = self.nested.as_ref()?;
        let envelope: serde_json::Value = serde_json::from_str(request["data"].as_str()?).ok()?;
        let rid = envelope["requestId"].as_str()?;
        if envelope["messageType"] != "NestedAppAuthRequest" || rid.is_empty() {
            return None;
        }
        let mut response =
            json!({"messageType":"NestedAppAuthResponse","requestId":rid,"success":false});
        let method = envelope["method"].as_str()?;
        let params = &envelope["tokenParams"];
        if method == "GetInitContext" {
            response["success"] = json!(true);
            response["initContext"] = json!({"sdkName":"Rusty Teams","sdkVersion":env!("CARGO_PKG_VERSION"),
                "accountContext":{"homeAccountId":format!("{}.{}",context.user_id,context.tenant_id),
                "environment":"login.microsoftonline.com","tenantId":context.tenant_id}});
        } else if method == "GetToken"
            && let Some((client, resource)) = self.requested_scope(params, &context.tenant_id)
        {
            let mut nested = nested.clone();
            nested["clientId"] = json!(client);
            if params["claims"].as_str().is_some_and(|s| !s.is_empty()) {
                nested["claims"] = params["claims"].clone();
            }
            return Some(json!({"kind":"authToken","id":request["id"],"uuidAsString":request["uuidAsString"],
                "origin":self.origin,"nestedApp":nested,"resource":resource,
                "bridge":{"requestId":rid,"tenant":context.tenant_id,"user":context.user_id,
                "forceRefresh":params["forceRefresh"]==true}}).to_string());
        } else {
            response["error"] = json!({"status":"NESTED_APP_AUTH_UNAVAILABLE"});
        }
        Some(json!({"kind":"post","message":{"id":request["id"],"uuidAsString":request["uuidAsString"],
            "args":[null,response.to_string()]}}).to_string())
    }

    fn requested_scope(
        &self,
        params: &serde_json::Value,
        tenant: &str,
    ) -> Option<(String, String)> {
        let client = params["clientId"].as_str()?;
        if !guid_resource(tenant)
            || params["authenticationScheme"]
                .as_str()
                .is_some_and(|v| !v.eq_ignore_ascii_case("bearer"))
            || (!params["claims"].is_null()
                && params["claims"] != ""
                && serde_json::from_str::<serde_json::Value>(params["claims"].as_str()?).ok()?
                    != json!({"access_token":{"xms_cc":{"values":["CP1"]}}}))
            || ["reqCnf", "keyId", "shrClaims", "shrNonce"]
                .iter()
                .any(|k| !params[*k].is_null() && params[*k] != "")
        {
            return None;
        }
        if let Some(authority) = params["authority"].as_str() {
            let url = Url::parse(authority).ok()?;
            if url.origin().ascii_serialization() != "https://login.microsoftonline.com"
                || !url.username().is_empty()
                || url.password().is_some()
                || url.query().is_some()
                || url.fragment().is_some()
                || !matches!(url.path().trim_matches('/'), "organizations" | "common")
                    && !url.path().trim_matches('/').eq_ignore_ascii_case(tenant)
            {
                return None;
            }
        }
        let mut scopes = params["scope"]
            .as_str()?
            .split_whitespace()
            .filter(|s| !matches!(*s, "openid" | "profile" | "offline_access" | "email"));
        let audience = scopes.next()?.strip_suffix("/.default")?;
        if scopes.next().is_some()
            || params["resource"]
                .as_str()
                .is_some_and(|r| !r.is_empty() && r.trim_end_matches('/') != audience)
        {
            return None;
        }
        if self.registrations.is_empty() {
            let registered = self.nested.as_ref()?["clientId"].as_str()?;
            if !registered.eq_ignore_ascii_case(client) {
                return None;
            }
            // Only the registered app can ask Entra for its existing delegated
            // consent. Bind the broker redirect to the installed tab origin.
            use session::trusted_url::{HostRule, trusted_https_url};
            let target = trusted_https_url(
                audience,
                &[
                    HostRule::Exact("graph.microsoft.com"),
                    HostRule::Exact("substrate.office.com"),
                    HostRule::Domain("office.net"),
                ],
            )?;
            if target.origin().ascii_serialization() != audience {
                return None;
            }
            return Some((registered.to_owned(), audience.to_owned()));
        }
        self.registrations
            .iter()
            .find(|(id, r)| {
                id.eq_ignore_ascii_case(client)
                    && (r.as_str() == audience
                        || guid_resource(r) && r.eq_ignore_ascii_case(audience))
            })
            .cloned()
    }

    fn grant(&self, request: &serde_json::Value) -> Option<String> {
        if !self.legacy_origin {
            return None;
        }
        let [value] = request["args"][0].as_array()?.as_slice() else {
            return None;
        };
        let requested = value.as_str()?;
        let resource = self.resources.iter().find(|r| {
            requested == r.as_str()
                || (guid_resource(r) && requested.eq_ignore_ascii_case(r))
                || (r.starts_with("https://") && requested.strip_suffix('/') == Some(r.as_str()))
        })?;
        let mut directive = json!({"kind":"authToken","id":request["id"],"uuidAsString":request["uuidAsString"],
            "resource":resource,"origin":self.origin});
        if let Some(nested) = &self.nested {
            directive["nestedApp"] = nested.clone();
        }
        Some(directive.to_string())
    }
}

pub struct Tab {
    pub context: HostContext,
    pub entity: String,
    pub group: String,
    pub principal: String,
    pub site_domain: String,
    pub full_trust: bool,
    pub auth: Option<PageAuth>,
    pub sub_page: Option<String>,
}

fn tab_locale() -> String {
    let lang = crate::ui_locale::active_language();
    let system = crate::ui_locale::os_language_tag().replace('_', "-");
    if system.contains('-') && system.split('-').next() == Some(lang.as_str()) {
        return system;
    }
    match lang.as_str() {
        "en" => "en-US".into(),
        "fr" => "fr-FR".into(),
        "de" => "de-DE".into(),
        "es" => "es-ES".into(),
        "it" => "it-IT".into(),
        "nl" => "nl-NL".into(),
        "pl" => "pl-PL".into(),
        _ => lang,
    }
}

impl Tab {
    fn personal_site(web_url: &str) -> Option<String> {
        let mut url = Url::parse(web_url).ok()?;
        if url.scheme() != "https"
            || !url.host_str()?.ends_with("-my.sharepoint.com")
            || !url.username().is_empty()
            || url.password().is_some()
            || url.port().is_some()
        {
            return None;
        }
        let parts = url
            .path()
            .trim_end_matches('/')
            .split('/')
            .collect::<Vec<_>>();
        let ["", "personal", owner, library] = parts.as_slice() else {
            return None;
        };
        if owner.is_empty() || library.is_empty() || owner.contains('%') || owner.contains('\\') {
            return None;
        }
        url.set_path(&format!("/personal/{owner}"));
        url.set_query(None);
        url.set_fragment(None);
        Some(url.into())
    }

    pub fn drive_template(template: &str, web_url: &str) -> Option<String> {
        let suffix = template.strip_prefix("https://{mySiteDomain}{mySitePath}")?;
        if suffix.split(['?', '#']).next() != Some("/_layouts/15/filebrowser.aspx") {
            return None;
        }
        Some(format!("{}{suffix}", Self::personal_site(web_url)?))
    }

    pub fn site_host(site: &str) -> String {
        Url::parse(site)
            .ok()
            .filter(|url| url.scheme() == "https")
            .and_then(|url| url.host_str().map(str::to_owned))
            .unwrap_or_default()
    }

    pub fn needs_site(template: &str) -> bool {
        template.contains("mySiteDomain") || template.contains("teamSiteDomain")
    }

    pub fn team_site_domain(site: &str) -> Option<String> {
        let tenant = site.strip_suffix("-my.sharepoint.com")?;
        (!tenant.is_empty()
            && tenant
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-'))
        .then(|| format!("{tenant}.sharepoint.com"))
    }

    pub fn resolve_team_site(
        template: &mut String,
        info: &mut serde_json::Value,
        site: &str,
    ) -> Option<()> {
        let domain = Self::team_site_domain(&Self::site_host(site))?;
        if !template.starts_with("https://{teamSiteDomain}/")
            || info["resource"] != "https://{teamSiteDomain}"
        {
            return None;
        }
        let entries = info["nestedAppAuthInfo"].as_array_mut()?;
        let mut matched = false;
        for entry in entries {
            if entry["redirectUri"] == "brk-multihub://{teamSiteDomain}" {
                entry["redirectUri"] = json!(format!("brk-multihub://{domain}"));
                matched = true;
            }
        }
        if !matched {
            return None;
        }
        info["resource"] = json!(format!("https://{domain}"));
        *template = template.replace("{teamSiteDomain}", &domain);
        Some(())
    }

    /// Let Teams broker authentication for installed full-trust tabs whose
    /// resource needs the Microsoft host. Only catalog IDs
    /// participate in the hash route, never caller-provided query strings.
    pub fn broker_url(&self, needs_broker: bool) -> Option<String> {
        if !needs_broker
            || !self.full_trust
            || self.auth.is_some()
            || self.context.web_application_resource.is_some()
            || !self.group.is_empty()
            || !self.context.conversation_id.is_empty()
        {
            return None;
        }
        let segment = |s: &str| {
            !s.is_empty()
                && !matches!(s, "." | "..")
                && s.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
        };
        if !segment(&self.context.app_id) || !segment(&self.entity) {
            return None;
        }
        Some(format!(
            "{}#/l/entity/{}/{}",
            crate::open_link::TEAMS_WEB,
            self.context.app_id,
            self.entity
        ))
    }

    pub fn content_url(&self, template: &str) -> Option<String> {
        let mut value = template.to_owned();
        let locale = tab_locale();
        let team_domain = Self::team_site_domain(&self.site_domain).unwrap_or_default();
        let context = &self.context;
        for (keys, text) in [
            (["page.id", "entityId"], self.entity.as_str()),
            (
                ["app.sessionId", "appSessionId"],
                context.session_id.as_str(),
            ),
            (
                ["app.host.sessionId", "sessionId"],
                context.session_id.as_str(),
            ),
            (["app.host.name", "hostName"], "Teams"),
            (["app.host.ringId", "ringId"], ""),
            (["page.renderingSurface", "renderingSurface"], ""),
            (["app.host.sourceOrigin", "sourceOrigin"], sdk::HOST_ORIGIN),
            (
                ["user.userPrincipalName", "userPrincipalName"],
                self.principal.as_str(),
            ),
            (
                ["sharepointSite.mySiteDomain", "mySiteDomain"],
                self.site_domain.as_str(),
            ),
            (
                ["sharepointSite.teamSiteDomain", "teamSiteDomain"],
                team_domain.as_str(),
            ),
            (["upn", "user.loginHint"], self.principal.as_str()),
            (["sharepointSite.teamSiteUrl", "teamSiteUrl"], ""),
            (["channel.membershipType", "channelType"], ""),
            (["chat.id", "chatId"], ""),
            (["meeting.id", "meetingId"], ""),
            (["user.tenant.teamsSku", "tenantSKU"], ""),
            (["user.licenseType", "userLicenseType"], ""),
            (["team.groupId", "groupId"], self.group.as_str()),
            (
                ["channel.id", "channelId"],
                context.conversation_id.as_str(),
            ),
            (["user.id", "userObjectId"], context.user_id.as_str()),
            (["user.tenant.id", "tid"], context.tenant_id.as_str()),
            (
                ["app.theme", "theme"],
                if context.dark { "dark" } else { "default" },
            ),
            (["app.locale", "locale"], locale.as_str()),
            (["app.host.clientType", "hostClientType"], "web"),
            (["app.frameContext", "frameContext"], "content"),
            // Substitute untrusted deep-link text last so encoded braces
            // in a subpage ID cannot expand into user profile fields.
            (
                ["page.subPageId", "subEntityId"],
                self.sub_page.as_deref().unwrap_or_default(),
            ),
        ] {
            let encoded = utf8_percent_encode(text, NON_ALPHANUMERIC).to_string();
            for key in keys {
                value = value
                    .replace(&format!("{{{key}}}"), &encoded)
                    .replace(&format!("%7B{key}%7D"), &encoded);
            }
        }
        let url = Url::parse(&value).ok()?;
        if url.scheme() != "https"
            || !url.username().is_empty()
            || url.password().is_some()
            || matches!(
                url.host_str()?,
                "teams.microsoft.com" | "teams.cloud.microsoft"
            )
        {
            return None;
        }
        Some(url.into())
    }

    /// Only the installed, full-trust UniHost surface can request OfficeHome.
    /// The shared TeamsJS handler continues to reject arbitrary GUID audiences.
    pub fn use_office_home(&mut self, url: &str, site_resource: bool) -> bool {
        if self.broker_url(site_resource).is_none() || OfficeLaunch::from_url(url).is_none() {
            return false;
        }
        self.auth = Some(PageAuth {
            page_url: url.into(),
            origin: "https://m365.cloud.microsoft".into(),
            nested: None,
            resources: vec![OFFICE_HOME.into()],
            registrations: vec![],
            legacy_origin: true,
        });
        true
    }

    pub fn uses_office_home(&self) -> bool {
        self.full_trust && self.auth.as_ref().is_some_and(|a| a.nested.is_none())
    }

    fn page_auth(&self, url: &str) -> Option<&PageAuth> {
        self.auth
            .as_ref()
            .filter(|auth| (self.full_trust || auth.nested.is_some()) && auth.page_url == url)
    }

    pub fn html(&self, url: &str, background: u32) -> String {
        let acquire = (self.page_auth(url).is_some()
            || self
                .context
                .web_application_resource
                .as_deref()
                .is_some_and(sdk::is_app_sso_resource))
        .then(session::token_acquirer_script);
        sdk::HostPage {
            task_url: url,
            background,
            token_acquirer_script: acquire.as_deref().unwrap_or("null"),
        }
        .html()
    }

    pub fn reply_for_page(&self, raw: &str, content_url: &str) -> Vec<String> {
        self.handle(raw, Some(content_url))
    }

    pub fn reply(&self, raw: &str) -> Vec<String> {
        self.handle(raw, None)
    }

    fn handle(&self, raw: &str, content_url: Option<&str>) -> Vec<String> {
        let Ok(input) = serde_json::from_str::<serde_json::Value>(raw) else {
            return vec![];
        };
        if input["kind"] != "sdk" {
            return vec![];
        }
        let request = &input["message"];
        let reply = |args: serde_json::Value| {
            json!({"kind":"post","message":{"id":request["id"],"uuidAsString":request["uuidAsString"],"args":args}}).to_string()
        };
        if request["func"] == "settings.getSettings"
            && let Some(url) = content_url
        {
            return vec![reply(json!([{"entityId":self.entity,"contentUrl":url}]))];
        }
        let func = request["func"].as_str().unwrap_or_default();
        let params = &request["args"][0];
        // Only the host can tag envelopes as dialog traffic. Replies carry
        // that ID back so a late token cannot reach a replacement dialog.
        if let Some(id) = input["dialogId"].as_u64() {
            let mut handled = sdk::handle(raw, &self.context);
            if let Some(sdk::Effect::OpenLink(url)) = handled.effect {
                if let Some(url) = external_url(&url) {
                    handled
                        .directives
                        .push(json!({"kind":"openExternal","url":url}));
                } else if let Some(url) = crate::open_link::teams_app_url(&url) {
                    handled.directives.push(json!({"kind":"openTab","url":url}));
                }
            }
            return handled
                .directives
                .into_iter()
                .map(|mut d| {
                    if func == "initialize" {
                        let mut config = sdk::runtime_config();
                        config["supports"]["dialog"]["url"]["parentCommunication"] = json!({});
                        d["message"]["args"][2] = json!(config.to_string());
                    }
                    d["dialogId"] = json!(id);
                    d.to_string()
                })
                .collect();
        }
        if matches!(func, "tasks.startTask" | "dialog.url.open" | "dialog.open") {
            // The dialog inherits this tab's context. Never send it to a
            // different origin, even one supplied as a fallback URL.
            let url = params["url"].as_str().and_then(|raw| Url::parse(raw).ok());
            if let (Some(url), Some(page)) = (url, content_url.and_then(|s| Url::parse(s).ok()))
                && url.scheme() == "https"
                && url.origin() == page.origin()
                && url.username().is_empty()
                && url.password().is_none()
                && params["completionBotId"].is_null()
                && params["card"].is_null()
            {
                return vec![
                    json!({"kind":"openDialog","url":url.as_str(),"appId":self.context.app_id,
                    "call":{"id":request["id"],"uuidAsString":request["uuidAsString"]},
                    "title":params["title"],"width":params["width"],"height":params["height"]})
                    .to_string(),
                ];
            }
            return vec![reply(json!(["Unsupported dialog", ""]))];
        }
        if matches!(func, "app.openLink" | "executeDeepLink")
            && let Some(url) = params.as_str().and_then(external_url)
        {
            return vec![
                reply(json!([true])),
                json!({"kind":"openExternal","url":url}).to_string(),
            ];
        }
        let current = func.starts_with("pages.currentApp.");
        let destination = match func {
            "pages.navigateToApp" => params["appId"]
                .as_str()
                .and_then(|app| page_link(app, Some(params))),
            "pages.currentApp.navigateTo" if self.group.is_empty() => {
                page_link(&self.context.app_id, Some(params))
            }
            "pages.currentApp.navigateToDefaultPage" if self.group.is_empty() => {
                page_link(&self.context.app_id, None)
            }
            "app.openLink" | "executeDeepLink" => params
                .as_str()
                .and_then(crate::open_link::teams_app_url)
                .and_then(|url| match target(&url)? {
                    Target::Personal(app, Some(page)) => {
                        // TeamsJS legacy clients send the same request as a deep link.
                        let mut params = link_context(&url)
                            .filter(|v| v.is_object())
                            .unwrap_or_else(|| json!({}));
                        params["pageId"] = json!(page);
                        page_link(&app, Some(&params))
                    }
                    Target::Personal(app, None) => page_link(&app, None),
                    Target::Channel(..) => Some(url),
                    Target::Task(_) => task_link(&url).map(|_| url),
                }),
            _ => None,
        };
        if current
            || matches!(
                func,
                "pages.navigateToApp" | "app.openLink" | "executeDeepLink"
            )
        {
            return match destination {
                Some(url) => vec![
                    reply(if current { json!([]) } else { json!([true]) }),
                    json!({"kind":"openTab","url":url}).to_string(),
                ],
                None if current => vec![reply(
                    json!([{"errorCode":1000,"message":"Unsupported page"}]),
                )],
                None => vec![reply(json!([false, "not supported"]))],
            };
        }
        let bridge = content_url
            .and_then(|url| self.page_auth(url))
            .filter(|a| a.nested.is_some());
        if func == "webStorage.isWebStorageClearedOnUserLogOut" {
            return vec![reply(json!([false]))];
        }
        if func == "nestedAppAuth.execute"
            && let Some(answer) = bridge.and_then(|a| a.bridge(request, &self.context))
        {
            return vec![answer];
        }
        if request["func"] == "authentication.getAuthToken"
            && let Some(grant) = content_url
                .and_then(|url| self.page_auth(url))
                .filter(|auth| self.full_trust && auth.legacy_origin)
                .and_then(|auth| auth.grant(request))
        {
            return vec![grant];
        }
        // TeamsJS getUser returns the host profile, never an access token.
        if self.full_trust
            && input["kind"] == "sdk"
            && input["message"]["func"] == "authentication.getUser"
        {
            let request = &input["message"];
            return vec![
                json!({"kind":"post","message":{
                    "id":request["id"],"uuidAsString":request["uuidAsString"],
                    "args":[true,{"oid":self.context.user_id,"tid":self.context.tenant_id,
                    "name":self.context.user_display_name,"preferred_username":self.principal,
                    "upn":self.principal,"unique_name":self.principal}]
                }})
                .to_string(),
            ];
        }
        // Only installed tabs with a validated manifest resource can use app SSO.
        if !matches!(
            input.pointer("/message/func").and_then(|v| v.as_str()),
            Some("initialize" | "getContext" | "registerHandler" | "authentication.getAuthToken")
        ) {
            return sdk::handle(raw, &self.context)
                .directives
                .into_iter()
                .filter(|d| d["kind"] == "post")
                .map(|d| d.to_string())
                .collect();
        }
        let mut handled = sdk::handle(raw, &self.context);
        for directive in &mut handled.directives {
            match input.pointer("/message/func").and_then(|f| f.as_str()) {
                Some("initialize") => {
                    directive["message"]["args"][0] = json!("content");
                    let mut config = sdk::runtime_config();
                    config["supports"]["dialog"] = json!({"url": {"parentCommunication": {}}});
                    config["supports"]["webStorage"] = json!({});
                    config["supports"]["pages"] = if self.group.is_empty() {
                        json!({"currentApp":{}})
                    } else {
                        json!({})
                    };
                    if bridge.is_some() {
                        // The TeamsJS bridge probes the fourth initialization argument.
                        config["supports"]["nestedAppAuth"] = json!({});
                        config["isNAAChannelRecommended"] = json!(true);
                        directive["message"]["args"][2] = directive["message"]["args"][3].clone();
                        directive["message"]["args"][3] = json!(config.to_string());
                    } else {
                        directive["message"]["args"][2] = json!(config.to_string());
                    }
                }
                Some("getContext") => {
                    let fields = &mut directive["message"]["args"][0];
                    fields["frameContext"] = json!("content");
                    fields["locale"] = json!(tab_locale());
                    fields["isFullScreen"] = json!(self.group.is_empty());
                    fields["isPersonalApp"] = json!(self.group.is_empty());
                    fields["entityId"] = json!(self.entity);
                    if let Some(id) = &self.sub_page {
                        fields["subEntityId"] = json!(id);
                    }
                    fields["sourceOrigin"] = json!(sdk::HOST_ORIGIN);
                    if !self.principal.is_empty() {
                        fields["userPrincipalName"] = json!(self.principal);
                        fields["loginHint"] = json!(self.principal);
                        fields["upn"] = json!(self.principal);
                    }
                    if !self.site_domain.is_empty() {
                        fields["mySiteDomain"] = json!(self.site_domain);
                        if let Some(domain) = Self::team_site_domain(&self.site_domain) {
                            fields["teamSiteDomain"] = json!(domain);
                        }
                    }
                    if let Some(fields) = fields.as_object_mut() {
                        fields.remove("chatId");
                        if !self.group.is_empty() {
                            fields.insert("groupId".into(), json!(self.group));
                            fields.insert("channelId".into(), json!(self.context.conversation_id));
                        }
                    }
                }
                _ => {}
            }
        }
        handled.directives.iter().map(ToString::to_string).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nested_sign_in_only_accepts_the_installed_origin_redirect_and_scope() {
        let app = "https://sample.cloud.microsoft";
        let aud = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let info = json!({"id":"00000000-0000-4000-8000-000000000001","resource":app,
            "nestedAppAuthInfo":[{"redirectUri":"brk-multihub://sample.cloud.microsoft","scopes":[
                "https://service.office.com/notes/.default",format!("{aud}/.default"),"https://other.example/.default","https://graph.microsoft.com/User.Read"]},
              {"redirectUri":"brk-multihub://other.cloud.microsoft","scopes":["https://graph.microsoft.com/.default"]}]});
        // A second registered redirect only receives its own nested scopes.
        // It cannot use legacy SSO or the first origin's scopes.
        let other = PageAuth::from_registration(&info, "https://other.cloud.microsoft/").unwrap();
        assert!(
            other
                .grant(&json!({"args":[["https://graph.microsoft.com"]]}))
                .is_none()
        );
        assert_eq!(other.resources, ["https://graph.microsoft.com"]);
        assert!(
            PageAuth::from_registration(&info, "https://unregistered.cloud.microsoft/").is_none()
        );
        assert!(
            PageAuth::from_registration(&info, "https://sample.cloud.microsoft.evil.example/")
                .is_none()
        );
        let auth = PageAuth::from_registration(&info, app).unwrap();
        let grant =
            |resources: serde_json::Value| auth.grant(&json!({"id":123,"args":[resources]}));
        let directive: serde_json::Value =
            serde_json::from_str(&grant(json!(["https://service.office.com/notes"])).unwrap())
                .unwrap();
        assert_eq!(directive["nestedApp"]["clientId"], info["id"]);
        assert_eq!(directive["origin"], app);
        assert_eq!(directive["id"], 123);
        assert!(grant(json!([aud.to_uppercase()])).is_some());
        for bad in [
            json!([]),
            json!([aud, "another"]),
            json!(["https://service.office.com"]),
            json!(["https://other.example"]),
            json!(["https://graph.microsoft.com"]),
        ] {
            assert!(grant(bad).is_none());
        }
    }

    #[test]
    fn on_demand_bridge_checks_client_service_and_claims() {
        let client = "00000000-0000-4000-8000-000000000001";
        let tenant = "00000000-0000-4000-8000-000000000002";
        let auth =
            PageAuth::from_registration(&json!({"id":client}), "https://demo.cloud.microsoft/")
                .unwrap();
        let mut params = json!({"clientId":client,"scope":"https://graph.microsoft.com/.default",
            "claims":json!({"access_token":{"xms_cc":{"values":["CP1"]}}}).to_string()});
        assert!(auth.requested_scope(&params, tenant).is_some());
        assert!(
            auth.grant(&json!({"args":[["https://graph.microsoft.com"]]}))
                .is_none()
        );
        params["clientId"] = json!(tenant);
        assert!(auth.requested_scope(&params, tenant).is_none());
        params["clientId"] = json!(client);
        for scope in [
            "https://graph.microsoft.com.evil.example/.default",
            "https://other.example/.default",
            "https://graph.microsoft.com/path/.default",
            "https://graph.microsoft.com/Mail.Read",
            "https://graph.microsoft.com/.default https://substrate.office.com/.default",
        ] {
            params["scope"] = json!(scope);
            assert!(auth.requested_scope(&params, tenant).is_none());
        }
        params["scope"] = json!("https://graph.microsoft.com/.default");
        params["claims"] = json!("{}");
        assert!(auth.requested_scope(&params, tenant).is_none());
    }

    #[test]
    fn each_registered_client_is_limited_to_its_own_scopes() {
        let first = "00000000-0000-4000-8000-000000000001";
        let second = "00000000-0000-4000-8000-000000000002";
        let tenant = "00000000-0000-4000-8000-000000000003";
        let auth=PageAuth::from_registration(&json!({"id":first,"resource":"https://demo.cloud.microsoft",
            "nestedAppAuthInfo":[{"redirectUri":"brk-multihub://demo.cloud.microsoft","scopes":["https://one.office.com/.default"]},
            {"clientId":second,"redirectUri":"brk-multihub://demo.cloud.microsoft","scopes":["https://two.office.com/.default"]}]}),
            "https://demo.cloud.microsoft/").unwrap();
        let allowed = |client: &str, scope: &str| {
            auth.requested_scope(&json!({"clientId":client,"scope":scope}), tenant)
                .is_some()
        };
        assert!(allowed(first, "https://one.office.com/.default"));
        assert!(allowed(second, "https://two.office.com/.default"));
        assert!(!allowed(first, "https://two.office.com/.default"));
        assert!(!allowed(second, "https://one.office.com/.default"));
        assert!(
            auth.grant(&json!({"args":[["https://two.office.com"]]}))
                .is_none()
        );
    }

    #[test]
    fn bridge_binds_client_scope_tenant_and_envelope() {
        let tenant = "11111111-1111-4111-8111-111111111111";
        let app = "https://demo.cloud.microsoft";
        let client = "00000000-0000-4000-8000-000000000001";
        let info = json!({"id":client,"resource":"https://service.office.com",
            "nestedAppAuthInfo":[{"redirectUri":"brk-multihub://demo.cloud.microsoft","scopes":["https://service.office.com/.default"]}]});
        let auth = PageAuth::from_registration(&info, app).unwrap();
        assert!(!auth.legacy_origin);
        let context = HostContext {
            user_id: "sample".into(),
            tenant_id: tenant.into(),
            user_display_name: String::new(),
            conversation_id: String::new(),
            app_id: "demo".into(),
            session_id: "s".into(),
            dark: true,
            web_application_resource: None,
        };
        let tab = Tab {
            context,
            auth: Some(auth),
            full_trust: false,
            entity: "page".into(),
            principal: String::new(),
            site_domain: String::new(),
            group: String::new(),
            sub_page: None,
        };
        let call = |url: &str, func: &str, method: &str, params: serde_json::Value| {
            let data = json!({"messageType":"NestedAppAuthRequest","requestId":"request","method":method,"tokenParams":params});
            let raw = json!({"kind":"sdk","message":{"func":func,"data":data.to_string(),"args":[],"id":7}});
            serde_json::from_str::<serde_json::Value>(&tab.reply_for_page(&raw.to_string(), url)[0])
                .unwrap()
        };
        let init = call(app, "initialize", "", json!(null));
        let config: serde_json::Value =
            serde_json::from_str(init["message"]["args"][3].as_str().unwrap()).unwrap();
        assert_eq!(config["supports"]["nestedAppAuth"], json!({}));
        let func = "nestedAppAuth.execute";
        let handshake = call(app, func, "GetInitContext", json!(null));
        let payload: serde_json::Value =
            serde_json::from_str(handshake["message"]["args"][1].as_str().unwrap()).unwrap();
        assert_eq!(payload["requestId"], "request");
        assert_eq!(payload["success"], true);
        let valid =
            json!({"clientId":client,"scope":"openid https://service.office.com/.default profile"});
        let grant = call(app, func, "GetToken", valid.clone());
        assert_eq!(grant["resource"], "https://service.office.com");
        assert_eq!(grant["bridge"]["tenant"], tenant);
        assert_eq!(grant["origin"], app);
        assert_eq!(
            call(
                "https://other.cloud.microsoft",
                func,
                "GetToken",
                valid.clone()
            )["kind"],
            "post"
        );
        for (key, value) in [
            ("clientId", "wrong"),
            ("authority", "https://login.microsoftonline.com/other"),
            ("claims", "extra"),
            ("scope", "https://graph.microsoft.com/.default"),
            ("scope", "https://service.office.com/.default extra"),
        ] {
            let mut bad = valid.clone();
            bad[key] = json!(value);
            let refused = call(app, func, "GetToken", bad);
            assert_eq!(refused["kind"], "post");
            assert!(refused.to_string().contains("NESTED_APP_AUTH_UNAVAILABLE"));
        }
        assert_eq!(
            call(app, "authentication.getUser", "", json!(null))["message"]["args"][0],
            false
        );
    }

    #[test]
    fn sharepoint_template_uses_only_the_signed_in_site() {
        let mut url = "https://{teamSiteDomain}/home".to_owned();
        let mut info = json!({"resource":"https://{teamSiteDomain}","nestedAppAuthInfo":[{"redirectUri":"brk-multihub://{teamSiteDomain}"}]});
        assert!(
            Tab::resolve_team_site(
                &mut url,
                &mut info,
                "https://demo-my.sharepoint.com.other.example"
            )
            .is_none()
        );
        Tab::resolve_team_site(
            &mut url,
            &mut info,
            "https://demo-my.sharepoint.com/personal/user",
        )
        .unwrap();
        assert_eq!(url, "https://demo.sharepoint.com/home");
        assert_eq!(
            info["nestedAppAuthInfo"][0]["redirectUri"],
            "brk-multihub://demo.sharepoint.com"
        );
    }

    #[test]
    fn drive_launch_uses_only_the_personal_site() {
        let root = "https://example-my.sharepoint.com/personal/test";
        assert_eq!(
            Tab::personal_site(&format!("{root}/Shared%20Documents/?x#test"))
                .unwrap()
                .as_str(),
            root
        );
        assert_eq!(Tab::drive_template("https://{mySiteDomain}{mySitePath}/_layouts/15/filebrowser.aspx?scenario=Teams&theme={theme}",&format!("{root}/Documents")).unwrap(),format!("{root}/_layouts/15/filebrowser.aspx?scenario=Teams&theme={{theme}}"));
        assert!(
            Tab::drive_template(
                "https://{mySiteDomain}{mySitePath}@evil.example",
                &format!("{root}/Documents")
            )
            .is_none()
        );
        for bad in [
            "https://example-my.sharepoint.com.evil.example/personal/test/documents",
            "https://example-my.sharepoint.com/sites/test/docs",
            "https://example-my.sharepoint.com/personal/a%2fb/docs",
        ] {
            assert!(Tab::personal_site(bad).is_none());
        }
    }

    #[test]
    fn office_launch_uses_only_the_trusted_manifest_path() {
        let mut tab = chatsvc::app_catalog::PersonalTab {
            app_id:"demo".into(), title:"Example".into(),entity:"home".into(),resource:None,
            url:"https://m365.cloud.microsoft/launch/sample/officeunihost/teams?source={sourceOrigin}&login_hint=untrusted#ignore".into(),
            microsoft_full_trust:false, personal_drive:false, site_resource:false, nested_auth:None,
        };
        assert!(OfficeLaunch::from_manifest(&tab).is_none());
        tab.microsoft_full_trust = true;
        let launch = OfficeLaunch::from_manifest(&tab)
            .unwrap()
            .with_account(Some("demo+work@example.invalid"));
        assert_eq!(
            launch.as_str(),
            "https://m365.cloud.microsoft/launch/sample?auth=2&login_hint=demo%2Bwork%40example.invalid"
        );
        for bad in [
            "https://m365.cloud.microsoft.example/launch/sample/officeunihost/teams",
            "https://m365.cloud.microsoft/launch/item/other/officeunihost/teams",
            "https://m365.cloud.microsoft/launch/a%2Fb/officeunihost/teams",
            "https://m365.cloud.microsoft/launch/sample",
            "http://m365.cloud.microsoft/launch/sample/officeunihost/teams",
        ] {
            tab.url = bad.into();
            assert!(OfficeLaunch::from_manifest(&tab).is_none());
        }
    }

    #[test]
    fn card_task_preserves_nested_query_and_dialog_size() {
        let link=task_link("https://teams.microsoft.com/l/task/demo?url=https%3A%2F%2Fapp.example%2Fform%3Fa%3D1%26b%3D2&title=Give%20Kudos&width=500&height=medium&completionBotId=bot").unwrap();
        assert_eq!(link.url, "https://app.example/form?a=1&b=2");
        assert_eq!(link.title.as_deref(), Some("Give Kudos"));
        let botless =
            task_link("https://teams.microsoft.com/l/task/demo?url=https://app.example/form")
                .unwrap();
        assert!(botless.bot.is_empty());
        assert_eq!((link.width, link.height), (500, 530));
        assert!(
            task_link("https://teams.microsoft.com/l/task/demo?url=javascript:alert(1)").is_none()
        );
    }
    #[test]
    fn typed_routes_never_take_an_arbitrary_web_url() {
        assert_eq!(
            target("https://teams.microsoft.com/l/channel/19%3Ach/tab%3A%3Atab1"),
            Some(Target::Channel("19:ch".into(), "tab1".into()))
        );
        assert_eq!(
            target("https://teams.microsoft.com/l/entity/demo/page?webUrl=https://bad.example"),
            Some(Target::Personal("demo".into(), Some("page".into())))
        );
        assert_eq!(target("https://other.example/l/app/demo"), None);
    }

    #[test]
    fn unihost_sign_in_is_limited_to_the_installed_office_surface() {
        let mut tab = Tab {
            full_trust: false,
            auth: None,
            sub_page: None,
            entity: "home".into(),
            group: String::new(),
            principal: String::new(),
            site_domain: String::new(),
            context: HostContext {
                user_id: "u".into(),
                user_display_name: "Sample".into(),
                tenant_id: "tenant".into(),
                conversation_id: String::new(),
                app_id: "sample".into(),
                session_id: "s".into(),
                dark: true,
                web_application_resource: None,
            },
        };
        let url = "https://m365.cloud.microsoft/launch/sample/officeunihost/teams?auth=2";
        assert!(!tab.use_office_home(url, true));
        tab.full_trust = true;
        assert!(!tab.use_office_home(url, false));
        assert!(!tab.use_office_home(
            "https://m365.cloud.microsoft.example/launch/demo/officeunihost/teams",
            true
        ));
        assert!(!tab.use_office_home("https://m365.cloud.microsoft/launch/sample", true));
        tab.context.conversation_id = "channel".into();
        assert!(!tab.use_office_home(url, true));
        tab.context.conversation_id.clear();
        assert!(tab.use_office_home(url, true));
        assert!(tab.broker_url(true).is_none());
        assert!(
            tab.html("https://outside.example", 0)
                .contains("const makeAcquirer = null;")
        );
        assert!(
            tab.page_auth("https://m365.cloud.microsoft/launch/other/officeunihost/teams")
                .is_none()
        );
        assert!(tab.page_auth("https://outside.example").is_none());
        assert!(tab.context.web_application_resource.is_none());
        let reply = |resources: serde_json::Value| {
            let request = json!({"kind":"sdk","message":{"func":"authentication.getAuthToken","id":4,"args":[resources,null,false]}});
            serde_json::from_str::<serde_json::Value>(
                &tab.reply_for_page(&request.to_string(), url)[0],
            )
            .unwrap()
        };
        assert_eq!(reply(json!([OFFICE_HOME]))["resource"], OFFICE_HOME);
        for resources in [
            json!([]),
            json!(["https://graph.microsoft.com"]),
            json!([OFFICE_HOME, "another"]),
        ] {
            assert_eq!(reply(resources)["message"]["args"][0], false);
        }
    }

    #[test]
    fn tab_page_uses_content_context_and_escapes_parameters() {
        let mut tab = Tab {
            full_trust: false,
            auth: None,
            sub_page: Some("a&b?#".into()),
            entity: "a&b".into(),
            group: "group".into(),
            principal: "demo+test@example.invalid".into(),
            site_domain: "files.example.invalid".into(),
            context: HostContext {
                user_id: "u".into(),
                user_display_name: "Example".into(),
                tenant_id: "org".into(),
                conversation_id: "19:channel".into(),
                app_id: "app".into(),
                session_id: "session".into(),
                dark: true,
                web_application_resource: None,
            },
        };
        assert_eq!(
            tab.content_url("https://demo.example/?page={page.id}&group={groupId}")
                .unwrap(),
            "https://demo.example/?page=a%26b&group=group"
        );
        assert!(
            tab.content_url("https://teams.microsoft.com/l/app/demo")
                .is_none()
        );
        assert!(tab.content_url("javascript:alert(1)").is_none());
        let resolved = tab.content_url("https://demo.example/?source={sourceOrigin}&id=%7BappSessionId%7D&host={app.host.name}&user={userPrincipalName}&site={mySiteDomain}&session={app.host.sessionId}").unwrap();
        let parsed = Url::parse(&resolved).unwrap();
        let params: std::collections::HashMap<_, _> = parsed.query_pairs().collect();
        assert_eq!(params["source"], sdk::HOST_ORIGIN);
        assert_eq!(params["id"], "session");
        assert_eq!(params["host"], "Teams");
        assert_eq!(params["user"], "demo+test@example.invalid");
        assert_eq!(params["site"], "files.example.invalid");
        assert_eq!(params["session"], "session");
        let call = |func: &str| {
            let raw = json!({"kind":"sdk","message":{"func":func,"id":1}}).to_string();
            let value: serde_json::Value = serde_json::from_str(&tab.reply(&raw)[0]).unwrap();
            value["message"]["args"][0].clone()
        };
        let page_reply = |name: &str, args: serde_json::Value| {
            let input = json!({"kind":"sdk","message":{"id":5,"func":name,"args":args}});
            let replies = tab.reply_for_page(&input.to_string(), "https://sample.example/tab");
            serde_json::from_str::<serde_json::Value>(replies.last().unwrap()).unwrap()
        };
        assert_eq!(call("getContext")["subEntityId"], "a&b?#");
        assert_eq!(
            page_reply("app.openLink", json!(["https://example.org/help"]))["kind"],
            "openExternal"
        );
        assert!(external_url("https://user@example.org/help").is_none());
        let task = "https://teams.microsoft.com/l/task/demo?url=https%3A%2F%2Fapp.example%2Fform&title=Test&width=720";
        let open_task = page_reply("app.openLink", json!([task]));
        assert_eq!(open_task["kind"], "openTab");
        assert_eq!(open_task["url"], task);
        assert_eq!(
            page_reply(
                "app.openLink",
                json!(["https://teams.microsoft.com/l/task/demo?url=http://app.example"])
            )["message"]["args"][0],
            false
        );
        assert_eq!(
            page_reply(
                "tasks.startTask",
                json!([{"url":"https://sample.example/form"}])
            )["kind"],
            "openDialog"
        );
        for options in [
            json!({"url":"https://other.example/form"}),
            json!({"card":{}}),
            json!({"url":"https://sample.example/form","completionBotId":"unknown"}),
        ] {
            assert_eq!(
                page_reply("tasks.startTask", json!([options]))["message"]["args"][0],
                "Unsupported dialog"
            );
        }
        let nested =
            json!({"kind":"sdk","dialogId":9,"message":{"id":4,"func":"initialize","args":[]}});
        let d: serde_json::Value = serde_json::from_str(
            &tab.reply_for_page(&nested.to_string(), "https://sample.example/tab")[0],
        )
        .unwrap();
        assert_eq!(d["dialogId"], 9);
        assert_eq!(d["message"]["args"][0], "task");
        assert_eq!(
            tab.content_url("https://sample.example/?x={page.subPageId}")
                .unwrap(),
            "https://sample.example/?x=a%26b%3F%23"
        );
        let nav = page_reply(
            "pages.navigateToApp",
            json!([{"appId":"app","pageId":"page 1","subPageId":"a&b?#","webUrl":"https://other.example"}]),
        );
        let route = nav["url"].as_str().unwrap();
        assert_eq!(
            target(route),
            Some(Target::Personal("app".into(), Some("page 1".into())))
        );
        assert_eq!(sub_page_id(route).as_deref(), Some("a&b?#"));
        let legacy = page_reply(
            "executeDeepLink",
            json!([format!("{route}&webUrl=https://other.example")]),
        );
        assert_eq!(legacy, nav);
        for key in ["channelId", "chatId"] {
            assert!(page_link("app", Some(&json!({"pageId":"page",(key):"unresolved"}))).is_none());
        }
        assert!(!route.contains("other.example"));
        assert_eq!(
            page_reply(
                "pages.navigateToApp",
                json!([{"appId":"..","pageId":"bad"}])
            )["message"]["args"][0],
            false
        );
        assert_eq!(
            page_reply("pages.currentApp.navigateToDefaultPage", json!([]))["kind"],
            "post"
        );
        let settings = page_reply("settings.getSettings", json!([]));
        assert_eq!(settings["message"]["args"][0]["entityId"], "a&b");
        assert_eq!(
            page_reply(
                "app.openLink",
                json!(["https://teams.microsoft.com/l/app/sample"])
            )["kind"],
            "openTab"
        );
        assert_eq!(
            page_reply("executeDeepLink", json!(["javascript:alert(1)"]))["message"]["args"][0],
            false
        );
        assert_eq!(call("getContext")["loginHint"], "demo+test@example.invalid");
        assert_eq!(call("initialize"), "content");
        assert_eq!(call("getContext")["channelId"], "19:channel");
        assert_eq!(call("getContext")["entityId"], "a&b");
        assert_eq!(call("authentication.getAuthToken"), false);
        assert_eq!(call("authentication.getUser"), false);
        assert!(tab.broker_url(true).is_none());
        tab.full_trust = true;
        assert!(tab.broker_url(true).is_none());
        tab.context.conversation_id.clear();
        tab.group.clear();
        assert!(tab.broker_url(true).is_none());
        let navigate = |func: &str| {
            let raw = json!({"kind":"sdk","message":{"func":func,"args":[{"appId":"other","pageId":"next"}]}});
            let directives = tab.reply(&raw.to_string());
            let ack: serde_json::Value = serde_json::from_str(&directives[0]).unwrap();
            assert_eq!(ack["message"]["args"], json!([]));
            let next: serde_json::Value = serde_json::from_str(&directives[1]).unwrap();
            target(next["url"].as_str().unwrap())
        };
        assert_eq!(
            navigate("pages.currentApp.navigateTo"),
            Some(Target::Personal("app".into(), Some("next".into())))
        );
        assert_eq!(
            navigate("pages.currentApp.navigateToDefaultPage"),
            Some(Target::Personal("app".into(), None))
        );
        tab.site_domain = "sample-my.sharepoint.com".into();
        let site = tab.content_url("https://sample.example/?domain={teamSiteDomain}&host=%7BsharepointSite.teamSiteDomain%7D").unwrap();
        assert!(
            Url::parse(&site)
                .unwrap()
                .query_pairs()
                .all(|(_, value)| value == "sample.sharepoint.com")
        );
        tab.entity = "page-1".into();
        assert!(tab.broker_url(false).is_none());
        assert_eq!(
            tab.broker_url(true).as_deref(),
            Some("https://teams.cloud.microsoft/v2/#/l/entity/app/page-1")
        );
        let raw =
            json!({"kind":"sdk","message":{"func":"authentication.getUser","id":7}}).to_string();
        let response: serde_json::Value = serde_json::from_str(&tab.reply(&raw)[0]).unwrap();
        assert_eq!(response["message"]["args"][1]["oid"], tab.context.user_id);
        assert_eq!(response["message"]["id"], 7);
        tab.context.web_application_resource = Some("api://demo.example/app".into());
        let raw = json!({"kind":"sdk","message":{"func":"authentication.getAuthToken","id":2,"args":["https://graph.microsoft.com"]}}).to_string();
        let directive: serde_json::Value = serde_json::from_str(&tab.reply(&raw)[0]).unwrap();
        assert_eq!(directive["kind"], "authToken");
        assert_eq!(directive["resource"], "api://demo.example/app");
    }
}
