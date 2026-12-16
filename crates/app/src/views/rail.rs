use app_base::open_link::{TEAMS_WEB, app_link, open_url};
use chatsvc::app_catalog::{AppListing, PersonalLaunch};
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    button::{Button, ButtonVariants as _},
    menu::{DropdownMenu as _, PopupMenuItem},
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::shortcuts::keys_for_label;
use super::sidebar::{SidebarTab, SidebarView};
use super::widgets::{RAIL_BADGE, badge_pill, filled_icon, icon};
use crate::activity::ActivityCenter;
use crate::agents::{AgentRuns, runs_handle};
use crate::app_state::{AppEvent, AppState};
use crate::i18n::tr;
use crate::sidebar_model::{any_unread_channel, unread_chat_count};
use crate::theme;
use app_ui_kit::layout::{RAIL_ITEM_WIDTH, RAIL_WIDTH};

const ITEM_HEIGHT: f32 = 52.;
const ICON_SIZE: f32 = 20.;
const LABEL_INSET: f32 = 2.;
const LABEL_HEIGHT: f32 = 12.;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RailBadge {
    None,
    Count(u32),
    Dot,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RailItem {
    tab: SidebarTab,
    label: String,
    shortcut_label: &'static str,
    icon: IconName,
    badge: RailBadge,
}

fn count_badge_for(count: usize) -> RailBadge {
    match count {
        0 => RailBadge::None,
        count => RailBadge::Count(count.min(u32::MAX as usize) as u32),
    }
}

fn rail_items(
    activity_unread: usize,
    unread_chats: usize,
    channel_dot: bool,
    calendar: bool,
    show_channels: bool,
    calls: bool,
    agents_running: Option<usize>,
) -> Vec<RailItem> {
    let mut items = vec![
        RailItem {
            tab: SidebarTab::Activity,
            label: tr("rail.activity"),
            shortcut_label: "Open Activity",
            icon: IconName::Bell,
            badge: count_badge_for(activity_unread),
        },
        RailItem {
            tab: SidebarTab::Chats,
            label: tr("rail.chat"),
            shortcut_label: "Show Chats",
            icon: IconName::MessageSquare,
            badge: count_badge_for(unread_chats),
        },
        RailItem {
            tab: SidebarTab::Channels,
            label: tr("rail.teams"),
            shortcut_label: "Show Channels",
            icon: IconName::Users,
            badge: if channel_dot {
                RailBadge::Dot
            } else {
                RailBadge::None
            },
        },
        RailItem {
            tab: SidebarTab::Calendar,
            label: tr("rail.calendar"),
            shortcut_label: "Open Calendar",
            icon: IconName::Calendar,
            badge: RailBadge::None,
        },
        RailItem {
            tab: SidebarTab::Calls,
            label: tr("rail.calls"),
            shortcut_label: "Show Calls",
            icon: IconName::Phone,
            badge: RailBadge::None,
        },
    ];
    if !show_channels {
        items.retain(|item| item.tab != SidebarTab::Channels);
    }
    if !calendar {
        items.retain(|item| item.tab != SidebarTab::Calendar);
    }
    if !calls {
        items.retain(|item| item.tab != SidebarTab::Calls);
    }
    if let Some(running) = agents_running {
        items.push(RailItem {
            tab: SidebarTab::Agents,
            label: tr("rail.agents"),
            shortcut_label: "Open Agents",
            icon: IconName::Bot,
            badge: count_badge_for(running),
        });
    }
    items
}

fn display_label(item: &RailItem) -> String {
    match item.tab {
        SidebarTab::Chats => tr("rail.chat_short"),
        SidebarTab::Calendar => tr("rail.calendar_short"),
        _ => item.label.clone(),
    }
}

fn tooltip_text(item: &RailItem) -> SharedString {
    match keys_for_label(item.shortcut_label) {
        Some(keys) => format!("{} ({keys})", item.label).into(),
        None => item.label.clone().into(),
    }
}

fn app_key(name: &str) -> String {
    name.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn app_entries(apps: Vec<AppListing>) -> Vec<AppListing> {
    // Entitlements also include channel, meeting and compose-only extensions.
    // Those remain available in their own context, outside the personal picker.
    let mut ids = std::collections::HashMap::<String, usize>::new();
    let mut entries = Vec::<AppListing>::new();
    for mut app in apps {
        if matches!(app.launch, PersonalLaunch::Unavailable) {
            continue;
        }
        app.name = app.name.trim().to_owned();
        if app.name.is_empty() || app_link(&app.id).is_none() {
            continue;
        }
        let id = app.id.to_ascii_lowercase();
        if let Some(&index) = ids.get(&id) {
            entries[index].icon = entries[index].icon.take().or(app.icon);
        } else {
            ids.insert(id, entries.len());
            entries.push(app);
        }
    }
    entries.sort_by_cached_key(|app| (app_key(&app.name), app.id.to_ascii_lowercase()));
    // Display names are publisher-controlled. Only the catalog ID identifies an app.
    for group in entries.chunk_by_mut(|a, b| app_key(&a.name) == app_key(&b.name)) {
        if group.len() > 1 {
            // Catalog IDs are ASCII. Show enough of the ID to distinguish neighbors.
            let width = group
                .windows(2)
                .map(|pair| {
                    pair[0]
                        .id
                        .bytes()
                        .zip(pair[1].id.bytes())
                        .take_while(|(a, b)| a.eq_ignore_ascii_case(b))
                        .count()
                        + 1
                })
                .max()
                .unwrap_or_default()
                .max(6);
            for app in group {
                app.name = format!("{} ({})", app.name, &app.id[..width.min(app.id.len())]);
            }
        }
    }
    entries
}

#[derive(Default)]
struct AppCatalog {
    owner: Option<(String, Option<String>)>,
    entries: Vec<AppListing>,
    generation: u64,
    pending: bool,
    failed: bool,
    refresh: bool,
}

impl AppCatalog {
    fn begin(&mut self, owner: (String, Option<String>)) -> Option<u64> {
        if self.owner.as_ref() != Some(&owner) {
            self.entries.clear();
            self.owner = Some(owner);
        } else if self.pending || !self.refresh {
            return None;
        }
        self.refresh = false;
        self.pending = true;
        self.generation += 1;
        Some(self.generation)
    }

    fn finish(&mut self, generation: u64, apps: Vec<AppListing>) {
        if generation != self.generation {
            return;
        }
        self.pending = false;
        let entries = app_entries(apps);
        self.failed = entries.is_empty();
        if !self.failed {
            self.entries = entries;
        }
    }
}

fn show_bot_chat(
    state: &Entity<AppState>,
    sidebar: &Entity<SidebarView>,
    chat: String,
    cx: &mut App,
) {
    #[cfg(windows)]
    super::shell::app_pane::dismiss(cx);
    sidebar.update(cx, |sidebar, cx| sidebar.open_tab(SidebarTab::Chats, cx));
    state.update(cx, |state, cx| {
        state.select(crate::app_state::Selection::Chat(chat), cx)
    });
}

// Unique 1:1 threads can have either member order (see find_echo_bot_thread).
// Probe only the manifest's personal bot. Opening Apps must never create a DM.
fn bot_threads(user: &str, bots: &[String]) -> Option<[String; 2]> {
    let user = uuid::Uuid::parse_str(user).ok()?;
    let bot = uuid::Uuid::parse_str(bots.first()?.strip_prefix("28:")?).ok()?;
    Some([
        format!("19:{user}_{bot}@unq.gbl.spaces"),
        format!("19:{bot}_{user}@unq.gbl.spaces"),
    ])
}

fn matches_bot_thread(thread: &serde_json::Value, id: &str, bot: &str) -> bool {
    // The pair ID alone does not distinguish a bot from an ordinary user.
    thread["id"]
        .as_str()
        .is_none_or(|actual| actual.eq_ignore_ascii_case(id))
        && thread["members"].as_array().is_some_and(|members| {
            members.len() == 2
                && members.iter().any(|member| {
                    member["id"]
                        .as_str()
                        .is_some_and(|mri| mri.eq_ignore_ascii_case(bot))
                })
        })
}

fn app_menu_item(name: &str, image: Option<String>) -> PopupMenuItem {
    let label = name.to_owned();
    let fallback = crate::card_state::BotIdentity {
        name: label.clone(),
        icon_url: None,
    };
    PopupMenuItem::element(move |_, _| {
        let initials = || super::avatar::bot_avatar(&fallback, 20.);
        let glyph = match image.as_ref().filter(|url| url.starts_with("https://")) {
            Some(url) => {
                let loading = fallback.clone();
                let failed = fallback.clone();
                img(super::image_memory::bounded(url.clone()))
                    .size(px(20.))
                    .flex_none()
                    .rounded(px(3.))
                    .object_fit(ObjectFit::Contain)
                    .with_loading(move || super::avatar::bot_avatar(&loading, 20.))
                    .with_fallback(move || super::avatar::bot_avatar(&failed, 20.))
                    .into_any_element()
            }
            None => initials(),
        };
        gpui_kit::component::h_flex()
            .items_center()
            .gap(px(9.))
            .py(px(2.))
            .child(glyph)
            .child(label.clone())
    })
    .aria_label(name.to_owned())
}

pub struct RailView {
    state: Entity<AppState>,
    activity: Entity<ActivityCenter>,
    sidebar: Entity<SidebarView>,
    runs: Option<Entity<AgentRuns>>,
    _observations: Vec<Subscription>,
    catalog: AppCatalog,
    bot_lookup: Option<Task<()>>,
}

fn item_element(item: &RailItem, active: bool) -> Stateful<Div> {
    rail_face(
        display_label(item),
        item.icon,
        item.badge,
        tooltip_text(item),
        active,
    )
}

fn rail_face(
    label: String,
    glyph: IconName,
    indicator: RailBadge,
    tooltip: SharedString,
    active: bool,
) -> Stateful<Div> {
    let color = if active {
        theme::accent_text()
    } else {
        theme::text_muted()
    };
    div()
        .id(SharedString::from(format!("rail-{label}")))
        .relative()
        .w(px(RAIL_ITEM_WIDTH))
        .h(px(ITEM_HEIGHT))
        .flex()
        .flex_col()
        .flex_none()
        .items_center()
        .justify_center()
        .pt(px(2.))
        .gap(px(4.))
        .rounded(px(10.))
        .cursor_pointer()
        .when(active, |button| button.bg(theme::surface_raised()))
        .when(!active, |button| {
            button.hover(|button| button.bg(theme::row_hover()))
        })
        .child(if active {
            filled_icon(glyph, ICON_SIZE, color)
        } else {
            icon(glyph, ICON_SIZE, color)
        })
        .child(
            div()
                .max_w(px(RAIL_ITEM_WIDTH - 2. * LABEL_INSET))
                .truncate()
                .h(px(LABEL_HEIGHT))
                .text_size(px(9.))
                .line_height(px(LABEL_HEIGHT))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(color)
                .child(label),
        )
        .children(badge(indicator))
        .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
}

impl RailView {
    pub fn new(
        state: Entity<AppState>,
        activity: Entity<ActivityCenter>,
        sidebar: Entity<SidebarView>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut observations = vec![
            cx.subscribe(&state, |this, _, event: &AppEvent, cx| {
                if matches!(event, AppEvent::Selection) {
                    this.bot_lookup = None;
                }
                if rail_event(event) {
                    cx.notify();
                }
            }),
            cx.observe(&activity, |_, _, cx| cx.notify()),
            cx.observe(&sidebar, |_, _, cx| cx.notify()),
        ];
        let runs = runs_handle(cx);
        if let Some(runs) = &runs {
            observations.push(cx.observe(runs, |_, _, cx| cx.notify()));
        }
        RailView {
            state,
            activity,
            sidebar,
            runs,
            _observations: observations,
            catalog: AppCatalog::default(),
            bot_lookup: None,
        }
    }

    fn open_bot_chat(&mut self, launch: &PersonalLaunch, cx: &mut Context<Self>) -> bool {
        self.bot_lookup = None;
        let PersonalLaunch::Chat { bots, has_tab } = launch else {
            return false;
        };
        let state = self.state.read(cx);
        if let Ok(Some(chat)) = state.store.bot_conversation(bots) {
            show_bot_chat(&self.state, &self.sidebar, chat, cx);
            return true;
        }
        if *has_tab {
            return false;
        }
        let ids = state
            .directory
            .me
            .as_ref()
            .and_then(|me| bot_threads(&me.user_id, bots));
        let engine = state.engine.clone();
        let bot = bots.first().cloned();
        let owner = self.catalog.owner.clone();
        let request = crate::runtime::spawn(async move {
            let engine = engine?;
            let bot = bot?;
            let listing = chatsvc::ChatListing::new(engine.remote().session());
            for id in ids? {
                if let Ok(thread) = listing.thread(&id).await
                    && matches_bot_thread(&thread, &id, &bot)
                {
                    return Some(id);
                }
            }
            None
        });
        self.bot_lookup = Some(cx.spawn(async move |this, cx| {
            let chat = request.await.ok().flatten();
            this.update(cx, |this, cx| {
                if this.catalog.owner != owner {
                    return;
                }
                if let Some(chat) = chat {
                    show_bot_chat(&this.state, &this.sidebar, chat, cx);
                } else {
                    this.state.update(cx, |state, cx| {
                        state.raise_notice(tr("rail.bot_chat_unavailable"), None, cx);
                    });
                }
            })
            .ok();
        }));
        true
    }

    fn item(&self, item: &RailItem, active: bool) -> AnyElement {
        let tab = item.tab;
        let sidebar = self.sidebar.clone();
        item_element(item, active)
            .on_click(move |_, _, cx| {
                #[cfg(windows)]
                super::shell::app_pane::dismiss(cx);
                sidebar.update(cx, |sidebar, cx| sidebar.open_tab(tab, cx));
            })
            .into_any_element()
    }

    fn apps(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let state = self.state.read(cx);
        if state.mode.demo || !state.mode.capabilities().teams_and_channels {
            return None;
        }
        let engine = state.engine.clone()?;
        let user = state.directory.me.as_ref()?.user_id.clone();
        if let Some(generation) = self.catalog.begin((user, state.orgs.active.clone())) {
            let request = crate::runtime::spawn(async move {
                chatsvc::app_catalog::installed(engine.remote().session()).await
            });
            cx.spawn(async move |this, cx| {
                let apps = request.await.ok().and_then(Result::ok).unwrap_or_default();
                this.update(cx, |this, cx| {
                    this.catalog.finish(generation, apps);
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
        let entries = self.catalog.entries.clone();
        let pending = self.catalog.pending;
        let refresh_label = if pending {
            tr("calendar.view.loading")
        } else if self.catalog.failed {
            tr("common.retry")
        } else {
            tr("rail.reload_apps")
        };
        let label = tr("rail.apps");
        let face = rail_face(
            label.clone(),
            IconName::LayoutGrid,
            RailBadge::None,
            label.into(),
            false,
        );
        let weak = cx.weak_entity();
        Some(
            Button::new("rail-teams-apps")
                .loading(pending && entries.is_empty())
                .ghost()
                .p_0()
                .w(px(RAIL_ITEM_WIDTH))
                .h(px(ITEM_HEIGHT))
                .child(face)
                .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut popup, _, menu_cx| {
                    #[cfg(windows)]
                    super::shell::app_pane::set_menu(Some(menu_cx.weak_entity()), menu_cx);
                    popup = popup.min_w(px(228.)).max_h(px(400.)).scrollable(true);
                    for AppListing {
                        id,
                        name,
                        icon,
                        launch,
                    } in &entries
                    {
                        let launch = launch.clone();
                        let rail = weak.clone();
                        let Some(link) = app_link(id) else { continue };
                        #[cfg(windows)]
                        let title = name.clone();
                        popup = popup.item(app_menu_item(name, icon.clone()).on_click(
                            move |_, _, cx| {
                                if rail
                                    .update(cx, |this, cx| this.open_bot_chat(&launch, cx))
                                    .unwrap_or(true)
                                {
                                    return;
                                }
                                #[cfg(windows)]
                                if crate::inline_video::available()
                                    && super::shell::app_pane::open(&link, title.clone(), cx)
                                {
                                    return;
                                }
                                open_url(cx, &link)
                            },
                        ));
                    }
                    if !entries.is_empty() {
                        popup = popup.separator();
                    }
                    popup
                        .item(
                            PopupMenuItem::new(tr("rail.teams_web"))
                                .on_click(|_, _, cx| open_url(cx, TEAMS_WEB)),
                        )
                        .item(
                            PopupMenuItem::new(refresh_label.clone())
                                .disabled(pending)
                                .on_click({
                                    let weak = weak.clone();
                                    move |_, _, cx| {
                                        weak.update(cx, |this, cx| {
                                            this.catalog.refresh = true;
                                            cx.notify();
                                        })
                                        .ok();
                                    }
                                }),
                        )
                })
                .on_open_change(|open, _, cx| {
                    #[cfg(windows)]
                    if !*open {
                        super::shell::app_pane::set_menu(None, cx);
                    }
                })
                .into_any_element(),
        )
    }

    fn agents_running(&self, cx: &App) -> Option<usize> {
        let runs = self.runs.as_ref()?;
        crate::agents::agents_enabled(cx).then(|| runs.read(cx).running_count())
    }
}

fn rail_event(event: &AppEvent) -> bool {
    matches!(
        event,
        AppEvent::Sidebar
            | AppEvent::Directory
            | AppEvent::Status
            | AppEvent::CallHistory
            | AppEvent::Activity
            | AppEvent::Selection
            | AppEvent::Refresh
    )
}

fn badge(badge: RailBadge) -> Option<Div> {
    Some(match badge {
        RailBadge::None => return None,
        RailBadge::Dot => div()
            .absolute()
            .top(px(8.))
            .left(px(31.))
            .size(px(7.))
            .rounded_full()
            .bg(theme::accent()),
        RailBadge::Count(count) => {
            badge_pill(count, RAIL_BADGE, theme::accent(), theme::on_accent())
                .absolute()
                .top(px(5.))
                .left(px(28.))
        }
    })
}

impl Render for RailView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let active = self.sidebar.read(cx).tab();
        let activity_unread = self.activity.read(cx).feed().bell_count()
            + crate::agent_api::unseen_proposal_count(cx);
        let (unread_chats, channel_dot, calendar, show_channels, calls, show_agents) = {
            let state = self.state.read(cx);
            let caps = state.mode.capabilities();
            (
                unread_chat_count(&state.sidebar.chats),
                any_unread_channel(&state.sidebar),
                state.calendar_available(),
                caps.teams_and_channels,
                caps.calls(),
                caps.mcp_agents,
            )
        };
        let agents = if show_agents {
            self.agents_running(cx)
        } else {
            None
        };
        let items = rail_items(
            activity_unread,
            unread_chats as usize,
            channel_dot,
            calendar,
            show_channels,
            calls,
            agents,
        );
        v_flex()
            .debug_selector(|| "shell/islands/rail".into())
            .w(px(RAIL_WIDTH))
            .h_full()
            .flex_none()
            .items_center()
            .gap(px(2.))
            .pt(px(0.))
            .children(items.iter().map(|item| self.item(item, item.tab == active)))
            .children(self.apps(cx))
    }
}

#[cfg(test)]
mod tests {
    use app_base::ui_locale::apply_locale;

    use super::{RailBadge, count_badge_for, display_label, rail_items, tooltip_text};
    use crate::i18n::tr;
    use crate::views::sidebar::SidebarTab;

    #[gpui_kit::test]
    fn app_menu_viewport_stays_fixed_while_rows_scroll(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
        use gpui_kit::test::TestWindowExt as _;
        use gpui_kit::*;
        cx.update(gpui_kit::init);
        let (window, menu) = cx.update(|cx| {
            crate::theme::apply(cx);
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                PopupMenu::build(window, cx, |mut menu, _, _| {
                    for i in 0..36 {
                        menu = menu.item(PopupMenuItem::element(move |_, _| {
                            div()
                                .id(i as usize)
                                .debug_selector(move || format!("row-{i}").into())
                                .h(px(28.))
                                .child(format!("App {i}"))
                        }));
                    }
                    menu.min_w(px(228.)).max_h(px(400.)).scrollable(true)
                })
            })
            .unwrap()
        });
        let mut visual = VisualTestContext::from_window(window, cx);
        let frame = |visual: &mut VisualTestContext| {
            visual.run_until_parked();
            visual.update(|window, cx| {
                window.render_frame(cx);
                menu.read(cx).viewport_bounds()
            })
        };
        let before = frame(&mut visual);
        assert!(before.size.height > px(0.));
        let row = visual.debug_bounds("row-7").unwrap();
        visual.simulate_event(ScrollWheelEvent {
            position: before.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(-140.))),
            ..Default::default()
        });
        assert_eq!(frame(&mut visual), before);
        assert!(visual.debug_bounds("row-7").unwrap().top() < row.top());
    }

    #[test]
    fn personal_surface_wins_over_a_group_only_alias() {
        let mut app = super::AppListing {
            id: "group".into(),
            name: "Example".into(),
            icon: None,
            launch: super::PersonalLaunch::Unavailable,
        };
        let group = app.clone();
        assert!(super::app_entries(vec![group.clone()]).is_empty());
        app.id = "personal".into();
        app.launch = super::PersonalLaunch::Tab;
        assert_eq!(super::app_entries(vec![group, app.clone()]), [app]);
    }

    #[test]
    fn same_name_apps_keep_their_own_icons_and_distinguishable_ids() {
        let app = |id: &str, name: &str, icon: Option<&str>| super::AppListing {
            id: id.into(),
            name: name.into(),
            icon: icon.map(str::to_owned),
            launch: super::PersonalLaunch::Tab,
        };
        let apps = super::app_entries(vec![
            app("example-a", "Demo", None),
            app("example-b", " DEMO ", Some("second")),
            app("EXAMPLE-A", "Alternate name", Some("first")),
            app("example-c", "Demo Agent", None),
        ]);
        assert_eq!(
            apps,
            [
                app("example-a", "Demo (example-a)", Some("first")),
                app("example-b", "DEMO (example-b)", Some("second")),
                app("example-c", "Demo Agent", None),
            ]
        );
    }

    #[test]
    fn uncached_bot_lookup_only_checks_the_signed_in_users_pair() {
        let user = "11111111-1111-1111-1111-111111111111";
        let bot = "22222222-2222-2222-2222-222222222222";
        assert_eq!(
            super::bot_threads(user, &[format!("28:{bot}")]),
            Some([
                format!("19:{user}_{bot}@unq.gbl.spaces"),
                format!("19:{bot}_{user}@unq.gbl.spaces"),
            ])
        );
        assert_eq!(super::bot_threads(user, &[]), None);
        assert_eq!(super::bot_threads(user, &[format!("8:{bot}")]), None);
        let id = format!("19:{user}_{bot}@unq.gbl.spaces");
        let mri = format!("28:{bot}");
        let mut thread = serde_json::json!({"id": id, "members": [
            {"id": format!("8:orgid:{user}")}, {"id": format!("8:orgid:{bot}")}
        ]});
        assert!(!super::matches_bot_thread(&thread, &id, &mri));
        thread["members"][1]["id"] = serde_json::json!(mri);
        assert!(super::matches_bot_thread(&thread, &id, &mri));
        assert!(!super::matches_bot_thread(&thread, "different", &mri));
    }

    #[test]
    fn refresh_preserves_good_apps_and_ignores_late_org_responses() {
        let mut catalog = super::AppCatalog::default();
        let home = ("user".to_string(), None);
        let app = super::AppListing {
            id: "a".into(),
            name: "Demo".into(),
            icon: None,
            launch: super::PersonalLaunch::Tab,
        };
        let first = catalog.begin(home.clone()).unwrap();
        catalog.finish(first, vec![app.clone()]);
        catalog.refresh = true;
        let second = catalog.begin(home.clone()).unwrap();
        assert_eq!(catalog.entries, [app.clone()]);
        assert!(catalog.begin(home.clone()).is_none());
        catalog.finish(second, vec![]);
        assert!(catalog.failed);
        assert_eq!(catalog.entries, [app.clone()]);
        catalog.refresh = true;
        let third = catalog.begin(home).unwrap();
        let guest = catalog
            .begin(("user".into(), Some("guest".into())))
            .unwrap();
        catalog.finish(third, vec![app.clone()]);
        assert!(catalog.pending && catalog.entries.is_empty());
        catalog.finish(guest, vec![app.clone()]);
        assert!(!catalog.failed);
        assert_eq!(catalog.entries, [app]);
        catalog.refresh = true;
        let next = catalog
            .begin(("user".into(), Some("guest".into())))
            .unwrap();
        let new_app = super::AppListing {
            id: "new".into(),
            name: "Replacement".into(),
            icon: None,
            launch: super::PersonalLaunch::Tab,
        };
        catalog.finish(next, vec![new_app.clone()]);
        assert_eq!(catalog.entries, [new_app]);
    }

    #[test]
    fn apps_deduplicate_ids_and_sort_by_name() {
        let app = |id: &str, name: &str| super::AppListing {
            id: id.into(),
            name: name.into(),
            icon: None,
            launch: super::PersonalLaunch::Tab,
        };
        let mut duplicate = app("ABC", "Duplicate");
        duplicate.icon = Some("https://cdn.example/demo.png".into());
        let apps = super::app_entries(vec![
            app("abc", "Zeta"),
            duplicate,
            app("def", "Alpha"),
            app("a/b", "Bad"),
        ]);
        assert_eq!(apps.len(), 2);
        assert_eq!(apps[0], app("def", "Alpha"));
        assert_eq!(apps[1].name, "Zeta");
        assert_eq!(
            apps[1].icon.as_deref(),
            Some("https://cdn.example/demo.png")
        );
    }

    #[test]
    fn items_follow_the_spec_order() {
        let _guard = crate::i18n::locale_test_lock();
        apply_locale("en");
        let tabs: Vec<SidebarTab> = rail_items(0, 0, false, true, true, true, None)
            .iter()
            .map(|item| item.tab)
            .collect();
        assert_eq!(
            tabs,
            [
                SidebarTab::Activity,
                SidebarTab::Chats,
                SidebarTab::Channels,
                SidebarTab::Calendar,
                SidebarTab::Calls
            ]
        );
    }

    #[test]
    fn french_rail_uses_short_labels_and_preserves_full_tooltips() {
        let _guard = crate::i18n::locale_test_lock();
        apply_locale("fr");
        let items = rail_items(0, 0, false, true, true, true, None);
        let chat = items
            .iter()
            .find(|item| item.tab == SidebarTab::Chats)
            .unwrap();
        let calendar = items
            .iter()
            .find(|item| item.tab == SidebarTab::Calendar)
            .unwrap();
        assert_eq!(display_label(chat), "Tchat");
        assert_eq!(display_label(calendar), "Agenda");
        assert_eq!(chat.label, "Conversation");
        assert_eq!(calendar.label, "Calendrier");
        assert!(tooltip_text(chat).starts_with("Conversation"));
        assert!(tooltip_text(calendar).starts_with("Calendrier"));
    }

    #[test]
    fn personal_context_shows_only_activity_and_chats() {
        apply_locale("en");
        let tabs: Vec<SidebarTab> = rail_items(0, 0, false, false, false, false, None)
            .iter()
            .map(|item| item.tab)
            .collect();
        assert_eq!(tabs, [SidebarTab::Activity, SidebarTab::Chats]);
    }

    #[test]
    fn calendar_is_left_out_when_unavailable() {
        let _guard = crate::i18n::locale_test_lock();
        apply_locale("en");
        let tabs: Vec<SidebarTab> = rail_items(0, 0, false, false, true, true, None)
            .iter()
            .map(|item| item.tab)
            .collect();
        assert!(!tabs.contains(&SidebarTab::Calendar));
        assert_eq!(tabs.len(), 4);
    }

    #[test]
    fn agents_comes_last_and_only_when_actions_exist() {
        let _guard = crate::i18n::locale_test_lock();
        apply_locale("en");
        assert_eq!(rail_items(0, 0, false, true, true, true, None).len(), 5);
        let with_agents = rail_items(0, 0, false, true, true, true, Some(2));
        assert_eq!(with_agents.len(), 6);
        assert_eq!(with_agents[5].tab, SidebarTab::Agents);
        assert_eq!(with_agents[5].label, tr("rail.agents"));
        assert_eq!(with_agents[5].badge, RailBadge::Count(2));
        assert_eq!(
            rail_items(0, 0, false, true, true, true, Some(0))[5].badge,
            RailBadge::None
        );
    }

    #[test]
    fn badges_follow_the_unread_inputs() {
        let _guard = crate::i18n::locale_test_lock();
        apply_locale("en");
        let items = rail_items(3, 5, true, true, true, true, None);
        assert_eq!(items[0].badge, RailBadge::Count(3));
        assert_eq!(items[1].badge, RailBadge::Count(5));
        assert_eq!(items[2].badge, RailBadge::Dot);
        assert_eq!(items[3].badge, RailBadge::None);
        assert_eq!(items[4].badge, RailBadge::None);
        let quiet = rail_items(0, 0, false, true, true, true, None);
        assert!(quiet.iter().all(|item| item.badge == RailBadge::None));
        assert_eq!(count_badge_for(usize::MAX), RailBadge::Count(u32::MAX));
    }

    #[cfg_attr(target_os = "macos", ignore = "needs Ctrl bindings")]
    #[test]
    fn every_item_shows_its_shortcut_in_the_tooltip() {
        let _guard = crate::i18n::locale_test_lock();
        apply_locale("en");
        let items = rail_items(0, 0, false, true, true, true, None);
        assert_eq!(tooltip_text(&items[0]), "Activity (Ctrl+1)");
        assert!(items.iter().all(|item| tooltip_text(item).ends_with(')')));
    }
}
