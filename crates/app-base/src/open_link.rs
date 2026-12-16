use gpui_kit::App;
use url::Url;

const WEB_SCHEMES: [&str; 2] = ["https", "http"];
const PLAIN_SCHEMES: [&str; 5] = ["mailto", "tel", "sip", "callto", "msteams"];
const OFFICE_SCHEMES: [&str; 8] = [
    "ms-word",
    "ms-excel",
    "ms-powerpoint",
    "ms-visio",
    "ms-access",
    "ms-project",
    "ms-publisher",
    "ms-infopath",
];

pub fn openable_url(raw: &str) -> Option<String> {
    let url = Url::parse(raw.trim()).ok()?;
    let scheme = url.scheme();
    let allowed = if WEB_SCHEMES.contains(&scheme) {
        url.host_str().is_some_and(|host| !host.is_empty())
    } else if PLAIN_SCHEMES.contains(&scheme) {
        url.host().is_none() && !url.path().contains('\\')
    } else if scheme == "onenote" {
        web_document(url.path()).is_some()
    } else if OFFICE_SCHEMES.contains(&scheme) {
        // Only `<command>[|<command>…]|u|<https document>`: other `|` arguments could hide a UNC path.
        matches!(
            url.path().split('|').collect::<Vec<_>>()[..],
            [ref commands @ .., "u", document]
                if !commands.is_empty()
                    && commands.iter().all(|command| {
                        !command.is_empty() && command.bytes().all(|b| b.is_ascii_alphanumeric())
                    })
                    && web_document(document).is_some()
        )
    } else {
        false
    };
    allowed.then(|| url.into())
}

/// The raw text must already be the parsed form: Office gets the raw text, so a form the
/// parser rewrites (`https:\\host\share`) would be checked as one thing and opened as another.
fn web_document(document: &str) -> Option<Url> {
    let parsed = Url::parse(document).ok()?;
    // Case-insensitive: the parser lowercases the host, which changes nothing Office sees.
    (parsed.scheme() == "https"
        && parsed.host_str().is_some()
        && parsed.as_str().eq_ignore_ascii_case(document))
    .then_some(parsed)
}

pub fn is_openable_url(raw: &str) -> bool {
    openable_url(raw).is_some()
}

pub struct TeamsAppHost(pub fn(&str, &mut App) -> bool);
impl gpui_kit::Global for TeamsAppHost {}

pub const TEAMS_WEB: &str = "https://teams.cloud.microsoft/v2/";

pub fn app_link(app_id: &str) -> Option<String> {
    if app_id.is_empty()
        || app_id == "."
        || app_id == ".."
        || !app_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-._".contains(&byte))
    {
        return None;
    }
    Some(format!("https://teams.microsoft.com/l/app/{app_id}"))
}

/// Only Teams app deep links go to the signed-in host. Never navigate to a
/// webUrl or task URL supplied in the query string ourselves.
pub fn teams_app_url(raw: &str) -> Option<String> {
    let mut url = Url::parse(raw.trim()).ok()?;
    if !url.username().is_empty() || url.password().is_some() || url.port().is_some() {
        return None;
    }
    let teams = matches!(
        url.host_str(),
        Some("teams.microsoft.com" | "teams.cloud.microsoft")
    );
    match url.scheme() {
        "https" if teams => {}
        "msteams" if teams || url.host().is_none() => {
            if !url.path().starts_with("/l/") || url.as_str().contains('\\') {
                return None;
            }
            url = Url::parse(&format!(
                "https://teams.microsoft.com{}",
                &url[url::Position::BeforePath..]
            ))
            .ok()?;
        }
        _ => return None,
    }
    let path = url.path().trim_end_matches('/');
    let parts = path.split('/').collect::<Vec<_>>();
    let app = match parts.as_slice() {
        ["", "l", "app" | "task", id] => !id.is_empty(),
        ["", "l", "entity", id, page] => !id.is_empty() && !page.is_empty(),
        ["", "l", "channel", id, tab] => {
            !id.is_empty()
                && (tab.starts_with("tab::") || tab.to_ascii_lowercase().starts_with("tab%3a%3a"))
        }
        _ => false,
    };
    (app || url.as_str() == TEAMS_WEB).then(|| url.to_string())
}

pub fn try_open_teams_app(cx: &mut App, raw: &str) -> bool {
    let Some(host) = cx.try_global::<TeamsAppHost>().map(|host| host.0) else {
        return false;
    };
    teams_app_url(raw).is_some_and(|url| host(&url, cx))
}

pub fn open_url(cx: &mut App, raw: &str) {
    if try_open_teams_app(cx, raw) {
        return;
    }
    match openable_url(raw) {
        Some(url) => cx.open_url(&url),
        None => crate::diagnostics::record(format!("refused to open a link: {}", scheme_of(raw))),
    }
}

fn scheme_of(raw: &str) -> &str {
    raw.trim()
        .split_once(':')
        .map_or("no scheme", |(scheme, _)| scheme)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_teams_apps_use_the_embedded_host() {
        for path in [
            "app/app-id",
            "entity/id/page?context=%7B%7D",
            "task/id?url=https%3A%2F%2Fexample.org",
            "channel/19%3Ac/tab%3A%3At",
        ] {
            let expected = format!("https://teams.microsoft.com/l/{path}");
            for prefix in [
                "https://teams.microsoft.com",
                "msteams:",
                "msteams://teams.microsoft.com",
            ] {
                assert_eq!(
                    teams_app_url(&format!("{prefix}/l/{path}")),
                    Some(expected.clone())
                );
            }
        }
        for url in [
            "https://teams.microsoft.com.example.org/l/app/id",
            "https://evil@teams.microsoft.com/l/app/id",
            "https://teams.microsoft.com:81/l/task/id",
            "msteams://evil.org/l/app/id",
            "https://teams.microsoft.com/l/chat/0/0",
            "https://teams.microsoft.com/l/meetup-join/abc",
            "https://teams.microsoft.com/l/channel/abc/general",
            "http://teams.microsoft.com/l/app/id",
        ] {
            assert_eq!(teams_app_url(url), None, "{url}");
        }
        assert!(app_link("../evil").is_none());
        assert!(app_link("app-id").is_some());
    }

    #[test]
    fn web_mail_and_teams_links_open() {
        for url in [
            "https://contoso.sharepoint.com/x.pdf",
            "http://intranet.example/x",
            "mailto:someone@example.com",
            "tel:+491234",
            "msteams:/l/chat/0/0",
            "onenote:https://contoso.sharepoint.com/n.one",
            "ms-word:ofe|u|https://contoso.sharepoint.com/a.docx",
            "ms-word:ofe|ofc|u|https://contoso.sharepoint.com/a.docx",
        ] {
            assert!(is_openable_url(url), "{url}");
        }
    }

    #[test]
    fn files_shares_and_local_handlers_do_not_open() {
        for url in [
            "\\\\203.0.113.5\\s\\x.lnk",
            "file:///C:/Windows/System32/calc.exe",
            "file://203.0.113.5/s/x.lnk",
            "search-ms:query=x&crumb=location:\\\\203.0.113.5\\s",
            "javascript:alert(1)",
            "ms-msdt:/id x",
            "ms-word:ofe|u|\\\\203.0.113.5\\s\\a.docx",
            "ms-word:ofe|u|\\\\203.0.113.5\\s\\a.docx|s|https://contoso.sharepoint.com/x",
            "ms-word:ofe|u|https://contoso.sharepoint.com/a.docx|u|\\\\203.0.113.5\\s\\a.docx",
            "ms-word:ofe|u|file:///C:/a.docx",
            "ms-word:ofe|u|https:\\\\203.0.113.5\\s\\a.docx",
            "ms-word:|u|https://contoso.sharepoint.com/a.docx",
            "ms-word:ofe|u|http://203.0.113.5/a.docx",
            "mailto:\\\\203.0.113.5\\s",
            "onenote:\\\\203.0.113.5\\s\\n.one",
            "onenote://203.0.113.5/s/n.one",
            "onenote:file:///C:/n.one",
            "C:\\Windows\\System32\\calc.exe",
            "",
        ] {
            assert!(!is_openable_url(url), "{url}");
        }
    }

    #[test]
    fn every_url_the_app_opens_goes_through_this_module() {
        let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let mut offenders = Vec::new();
        visit(&crates, &mut offenders);
        assert!(
            offenders.is_empty(),
            "use app_base::open_link::open_url instead of cx.open_url: {offenders:#?}"
        );
    }

    fn visit(directory: &std::path::Path, offenders: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(directory) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if path.file_name().is_some_and(|name| name != "target") {
                    visit(&path, offenders);
                }
                continue;
            }
            if path.extension().is_none_or(|extension| extension != "rs")
                || path.ends_with("app-base/src/open_link.rs")
            {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            for (number, line) in text.lines().enumerate() {
                if line.contains("cx.open_url(") {
                    offenders.push(format!("{}:{}", path.display(), number + 1));
                }
            }
        }
    }
}
