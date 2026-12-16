use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::app_state::AppHandle;
use crate::i18n::tr;
use crate::inline_video::native_windows::Native;
use crate::runtime;
use crate::theme;
use app_base::task_dialog::{
    sdk,
    tab::{self, Tab, Target},
};
use webview::EmbedEvent;

#[derive(Default)]
struct AppPane {
    page: Option<Page>,
    obscured: bool,
    menu: Option<WeakEntity<gpui_kit::component::menu::PopupMenu>>,
}

impl Global for AppPane {}

enum Launch {
    Office(tab::OfficeLaunch),
    Hosted(String, Tab, Option<tab::OfficeLaunch>, Option<String>),
}

struct Page {
    title: String,
    url: String,
    native: Option<Native>,
    request: uuid::Uuid,
    definition: String,
    loading: bool,
    attempted: bool,
    launch: Option<Launch>,
    website: Option<tab::OfficeLaunch>,
    tab_failed: bool,
    can_switch_host: bool,
}

impl Drop for Page {
    fn drop(&mut self) {
        if let Some(native) = self.native.take() {
            native.close();
        }
    }
}

pub(crate) fn open(url: &str, title: String, cx: &mut App) -> bool {
    open_channel(url, title, "", cx)
}

pub(crate) fn open_channel(url: &str, title: String, definition: &str, cx: &mut App) -> bool {
    open_with_host(url, title, definition, false, cx)
}

fn open_with_host(url: &str, title: String, definition: &str, teams: bool, cx: &mut App) -> bool {
    let Some(url) = app_base::open_link::teams_app_url(url) else {
        return false;
    };
    let Some(handle) = cx.try_global::<AppHandle>().map(|handle| handle.0.clone()) else {
        return false;
    };
    let state = handle.read(cx);
    let Some(engine) = state.engine.clone() else {
        return false;
    };
    let Some(target) = tab::target(&url) else {
        return false;
    };
    let sub_page = tab::sub_page_id(&url);
    let (id, channel_team) = match &target {
        Target::Task(_) => return handle.update(cx, |state, cx| state.open_task_link(&url, cx)),
        Target::Channel(channel, _) => (
            "",
            state
                .store
                .channel(channel)
                .ok()
                .flatten()
                .map(|c| c.team_id),
        ),
        Target::Personal(id, _) => (id.as_str(), None),
    };
    let expected_app = definition.to_owned();
    let known = state
        .bot_apps
        .values()
        .flatten()
        .find(|app| !id.is_empty() && (app.app_id.eq_ignore_ascii_case(id) || app.has_bot(id)))
        .cloned();
    let catalog_id = if matches!(target, Target::Personal(_, None)) {
        id.to_owned()
    } else {
        known
            .as_ref()
            .map(|a| a.app_id.clone())
            .unwrap_or_else(|| id.to_owned())
    };
    let active = state
        .selection
        .as_ref()
        .map(|s| s.conversation_id().to_owned());
    let request = uuid::Uuid::new_v4();
    crate::inline_video::stop(cx);
    cx.default_global::<AppPane>().page = Some(Page {
        title,
        url,
        native: None,
        request,
        definition: definition.to_owned(),
        loading: true,
        attempted: false,
        launch: None,
        website: None,
        tab_failed: false,
        can_switch_host: false,
    });
    cx.refresh_windows();
    let dark = app_base::theme::palette().shade.is_dark();
    let lookup = runtime::spawn(async move {
        let mut resource = None;
        let mut website = None;
        let mut site_resource = false;
        let mut nested_info = None;
        let mut full_trust = false;
        let mut profile = (String::new(), String::new());
        let (template, entity, app_id, label, group, channel) =
            if let Target::Channel(channel, tab_id) = &target {
                let team = channel_team?;
                let (url, entity, app, label) = engine
                    .remote()
                    .channel_tab_content(&team, channel, tab_id, &expected_app)
                    .await
                    .ok()??;
                let registration = chatsvc::app_catalog::channel_registration(
                    engine.remote().session(),
                    &app,
                    &url,
                )
                .await
                .ok()??;
                resource = registration.resource;
                nested_info = registration.nested_auth;
                full_trust = registration.microsoft_full_trust
                    && session::trusted_url::is_trusted_https_url(
                        &url,
                        &session::trusted_url::MICROSOFT_HOSTS,
                    );
                if Tab::needs_site(&url)
                    || url.contains("userPrincipalName")
                    || url.contains("loginHint")
                    || full_trust
                    || nested_info.is_some()
                {
                    profile = engine.remote().tab_profile().await.unwrap_or_default();
                }
                (url, entity, app, label, team, channel.clone())
            } else {
                let Target::Personal(_, page) = &target else {
                    return None;
                };
                let page = page.as_deref();
                if catalog_id.is_empty() {
                    return None;
                }
                let session = engine.remote().session();
                let personal = chatsvc::app_catalog::personal_tab(session, &catalog_id, page)
                    .await
                    .ok()
                    .flatten();
                if let Some(mut tab) = personal {
                    if tab.personal_drive {
                        let drive = engine.remote().my_drive_web_url().await.ok()??;
                        tab.url = Tab::drive_template(&tab.url, &drive)?;
                        profile.1 = drive;
                    } else if Tab::needs_site(&tab.url) || tab.url.contains("userPrincipalName") {
                        profile = engine.remote().tab_profile().await.unwrap_or_default();
                    }
                    site_resource = tab.site_resource;
                    nested_info = tab.nested_auth.take();
                    full_trust = tab.microsoft_full_trust
                        && session::trusted_url::is_trusted_https_url(
                            &tab.url,
                            &session::trusted_url::MICROSOFT_HOSTS,
                        );
                    if profile.0.is_empty()
                        && (full_trust
                            || nested_info.is_some()
                            || tab.personal_drive
                            || tab.url.contains("userPrincipalName"))
                    {
                        profile.0 = engine
                            .remote()
                            .me()
                            .await
                            .ok()
                            .and_then(|me| me.user_principal_name.or(me.mail))
                            .unwrap_or_default();
                    }
                    if profile.1.is_empty() && Tab::needs_site(&tab.url) {
                        profile.1 = engine
                            .remote()
                            .my_drive_web_url()
                            .await
                            .ok()
                            .flatten()
                            .unwrap_or_default();
                    }
                    if tab.microsoft_full_trust
                        && site_resource
                        && tab.url.starts_with("https://{teamSiteDomain}/")
                    {
                        Tab::resolve_team_site(&mut tab.url, nested_info.as_mut()?, &profile.1)?;
                        full_trust = session::trusted_url::is_trusted_https_url(
                            &tab.url,
                            &session::trusted_url::MICROSOFT_HOSTS,
                        );
                    }
                    if matches!(target, Target::Personal(_, None)) {
                        website = tab::OfficeLaunch::from_manifest(&tab)
                            .map(|launch| launch.with_account(Some(&profile.0)));
                    }
                    resource = tab.resource;
                    (
                        tab.url,
                        tab.entity,
                        tab.app_id,
                        tab.title,
                        String::new(),
                        String::new(),
                    )
                } else {
                    let id = catalog_id;
                    let app = match known {
                        Some(app) => app,
                        None => engine
                            .chat_apps(active.as_deref()?)
                            .await
                            .ok()?
                            .into_iter()
                            .find(|app| app.app_id.eq_ignore_ascii_case(&id) || app.has_bot(&id))?,
                    };
                    let (entity, url) = app
                        .personal_tabs
                        .iter()
                        .find(|(entity, _)| page.is_none_or(|page| entity == page))?;
                    if !app.allows_task_url(url) {
                        return None;
                    }
                    (
                        url.clone(),
                        entity.clone(),
                        id,
                        app.name,
                        String::new(),
                        String::new(),
                    )
                }
            };
        let identity = engine.dialog_identity().await.ok()?;
        let context = sdk::HostContext {
            user_id: identity.user_id,
            user_display_name: identity.display_name,
            tenant_id: identity.tenant_id,
            conversation_id: channel,
            app_id,
            session_id: request.to_string(),
            dark,
            web_application_resource: resource,
        };
        let mut tab = Tab {
            full_trust,
            auth: None,
            sub_page,
            principal: profile.0,
            site_domain: Tab::site_host(&profile.1),
            context,
            entity,
            group,
        };
        let url = tab.content_url(&template)?;
        if !teams {
            if full_trust || nested_info.is_some() {
                tab.auth = nested_info
                    .as_ref()
                    .and_then(|info| tab::PageAuth::from_registration(info, &url));
                if tab.auth.is_none() {
                    tab.use_office_home(&url, site_resource);
                }
            }
        }
        let host = tab.broker_url(teams && site_resource);
        Some((label, Launch::Hosted(url, tab, website, host)))
    });
    cx.spawn(async move |cx| {
        let result = lookup.await.ok().flatten();
        cx.update(|cx| {
            let Some(page) = cx
                .global_mut::<AppPane>()
                .page
                .as_mut()
                .filter(|page| page.request == request)
            else {
                return;
            };
            page.loading = false;
            if let Some((label, launch)) = result {
                page.title = label;
                page.launch = Some(launch);
            }
            cx.refresh_windows();
        });
    })
    .detach();
    true
}

pub(crate) fn dismiss(cx: &mut App) {
    if cx.has_global::<AppPane>() && cx.global_mut::<AppPane>().page.take().is_some() {
        cx.refresh_windows();
    }
}

pub(crate) fn set_menu(
    menu: Option<WeakEntity<gpui_kit::component::menu::PopupMenu>>,
    cx: &mut App,
) {
    cx.default_global::<AppPane>().menu = menu;
    cx.refresh_windows();
}

pub(crate) fn overlay(cx: &App) -> (bool, Option<Bounds<Pixels>>) {
    cx.try_global::<AppPane>()
        .map(|pane| {
            (
                pane.obscured || pane.page.is_some(),
                pane.menu
                    .as_ref()
                    .and_then(WeakEntity::upgrade)
                    .map(|menu| menu.read(cx).viewport_bounds().dilate(px(1.))),
            )
        })
        .unwrap_or_default()
}

pub(super) fn set_obscured(obscured: bool, cx: &mut App) {
    if cx.has_global::<AppPane>() {
        cx.global_mut::<AppPane>().obscured = obscured;
    }
}

pub(super) fn render(window: &Window, cx: &mut App) -> Option<AnyElement> {
    let page = cx.default_global::<AppPane>().page.as_mut()?;
    let mut watch = None;
    let open = page.launch.take().and_then(|launch| {
        page.attempted = true;
        match launch {
            Launch::Office(route) => Native::office(route, window),
            Launch::Hosted(url, tab, website, host) => {
                page.website = website;
                if let Some(host) = host {
                    return Native::app(
                        &host,
                        webview::AppDocument::Teams { content_url: url },
                        window,
                    );
                }
                page.can_switch_host = tab.uses_office_home();
                Native::app(
                    &sdk::host_page_url(),
                    webview::AppDocument::Local {
                        html: tab.html(&url, theme::background_hex()),
                        reply: Box::new(move |raw| tab.reply_for_page(raw, &url)),
                    },
                    window,
                )
            }
        }
    });
    if let Some((native, events)) = open {
        page.native = Some(native);
        watch = Some((page.request, events));
    }
    let url = page.url.clone();
    let title = page.title.clone();
    let retry_url = url.clone();
    let definition = page.definition.clone();
    let header = h_flex()
        .w_full()
        .flex_none()
        .gap(px(6.))
        .px(px(12.))
        .py(px(8.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_color(theme::text())
                .child(title.clone()),
        )
        .when(page.can_switch_host, |header| {
            let (url, title, definition) = (url.clone(), title.clone(), definition.clone());
            header.child(
                Button::new("app-use-teams-host")
                    .ghost()
                    .label(tr("rail.use_teams_host"))
                    .on_click(move |_, _, cx| {
                        open_with_host(&url, title.clone(), &definition, true, cx);
                    }),
            )
        })
        .child(
            Button::new("app-retry")
                .ghost()
                .label(tr("common.retry"))
                .on_click(move |_, _, cx| {
                    open_channel(&retry_url, title.clone(), &definition, cx);
                }),
        )
        .child(
            Button::new("app-web")
                .ghost()
                .label(tr("rail.teams_web"))
                .on_click(move |_, _, cx| {
                    super::open_web_window(&url, cx);
                }),
        )
        .child(
            Button::new("app-close")
                .ghost()
                .label(tr("common.close"))
                .on_click(|_, _, cx| dismiss(cx)),
        );
    let body = if page.tab_failed {
        let request = page.request;
        v_flex()
            .flex_1()
            .items_center()
            .justify_center()
            .gap(px(12.))
            .child(tr("rail.tab_failed"))
            .when(page.website.is_some(), |body| {
                body.child(
                    Button::new("open-app-website")
                        .label(tr("rail.open_website"))
                        .on_click(move |_, _, cx| {
                            if let Some(page) = cx
                                .global_mut::<AppPane>()
                                .page
                                .as_mut()
                                .filter(|page| page.request == request)
                                && let Some(website) = page.website.take()
                            {
                                page.can_switch_host = false;
                                page.launch = Some(Launch::Office(website));
                                page.tab_failed = false;
                                cx.refresh_windows();
                            }
                        }),
                )
            })
            .into_any_element()
    } else if page.native.is_none() {
        div()
            .flex_1()
            .flex()
            .items_center()
            .justify_center()
            .p(px(20.))
            .text_color(theme::text_muted())
            .child(if page.loading {
                "…".to_owned()
            } else if page.attempted {
                tr("rail.app_start_failed")
            } else {
                tr("rail.app_unavailable")
            })
            .into_any_element()
    } else {
        // The deferred menu is measured after the main pane during prepaint.
        // Apply its native window cutout in paint, when both bounds are current.
        canvas(
            |bounds, window, _| window.content_mask().bounds.intersect(&bounds),
            |_, bounds, window, cx| {
                let pane = cx.global::<AppPane>();
                if let Some(native) = pane.page.as_ref().and_then(|page| page.native.as_ref()) {
                    let menu = pane
                        .menu
                        .as_ref()
                        .and_then(WeakEntity::upgrade)
                        .map(|menu| menu.read(cx).viewport_bounds().dilate(px(1.)));
                    native.place(
                        bounds,
                        menu.as_slice(),
                        window.scale_factor(),
                        !pane.obscured && bounds.size.width > px(0.) && bounds.size.height > px(0.),
                    );
                }
            },
        )
        .w_full()
        .flex_1()
        .min_h_0()
        .into_any_element()
    };
    if let Some((request, mut events)) = watch {
        cx.spawn(async move |cx| {
            while let Some(event) = events.recv().await {
                let link = match &event {
                    EmbedEvent::NewWindow(target)
                        if session::trusted_url::is_trusted_https_url(
                            target,
                            &session::trusted_url::MICROSOFT_HOSTS,
                        ) =>
                    {
                        Some(target)
                    }
                    EmbedEvent::ExternalLink(target) => Some(target),
                    _ => None,
                };
                if let Some(target) = link {
                    cx.update(|cx| {
                        if cx
                            .global::<AppPane>()
                            .page
                            .as_ref()
                            .is_some_and(|p| p.request == request)
                        {
                            app_base::open_link::open_url(cx, target);
                        }
                    });
                }
                if matches!(event, EmbedEvent::Closed | EmbedEvent::TabFailed) {
                    cx.update(|cx| {
                        if let Some(page) = cx
                            .global_mut::<AppPane>()
                            .page
                            .as_mut()
                            .filter(|p| p.request == request)
                        {
                            if let Some(native) = page.native.take() {
                                native.close();
                            }
                            page.tab_failed = event == EmbedEvent::TabFailed;
                            cx.refresh_windows();
                        }
                    });
                    break;
                }
            }
        })
        .detach();
    }
    Some(
        v_flex()
            .h_full()
            .flex_1()
            .min_w_0()
            .bg(theme::surface())
            .child(header)
            .child(body)
            .into_any_element(),
    )
}
