//! Calendar list pane left of the grid, laid out like Teams: heading, mini month,
//! Add calendar, and one collapsible group per account with show/hide boxes.

use app_ui_kit::list_cursor::round_ring;
use app_ui_kit::spoken::{SpokenControl as _, announcement, read_heading, read_news, read_text};
use std::cell::Cell;
use std::collections::HashMap;
use std::ops::Bound;
use std::rc::Rc;

use chatsvc::outlook_people_calendars::{PeopleGroup, PeopleList, PersonCalendar};
use chrono::Local;
use gpui_kit::assets::IconName;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use store::{
    CalDavAccount, CalDavCalendarInfo, CalendarAccounts, GoogleAccount, IcsSubscription,
    OutlookCalendarInfo,
};

use super::add_person_calendar::open_add_from_directory;
use super::calendar_view::CalendarView;
use super::people_group_dialogs::{confirm_delete_group, open_group_name};
use super::person_color_dialog::open_custom_color;
use super::picker_rows::{
    CalendarFace, GroupFold, KeptRows, PickerGroup, PickerKeys, PickerPart, PickerRow, RowFace,
    RowMenu, picker_list,
};
use crate::CalendarState;
use crate::app_state::AppState;
use crate::call::calendar_list::{GroupCheck, group_check, listed_calendars, offers_show_all};
use crate::call::calendar_prefs::{CalendarPrefs, OUTLOOK_GROUP, OUTLOOK_GROUPS};
use crate::call::week_grid::{google_calendar_index, outlook_calendar_index};
use crate::i18n::tr;
use crate::people_calendars::{PERSON_COLORS, PeopleCalendars};
use crate::settings_section::SettingsSection;
use crate::theme;
use crate::views::widgets::icon;
use app_ui_kit::mini_month::MiniMonth;

pub const PICKER_WIDTH: f32 = 236.;
pub const CALENDAR_PANE_TAG: &str = "shell/islands/calendar/picker";
pub const MINI_MONTH_TAG: &str = "shell/islands/calendar/picker/mini-month";
pub const PEOPLE_GROUP_TAG: &str = "shell/islands/calendar/picker/people";
pub const OTHER_PEOPLE_GROUP_TAG: &str = "shell/islands/calendar/picker/other-people";
pub const ORG_TEAM_GROUP_TAG: &str = "shell/islands/calendar/picker/org-team";
pub const PERSON_LOADING_TAG: &str = "shell/islands/calendar/picker/person-loading";
pub const PEOPLE_FAILED_TAG: &str = "shell/islands/calendar/picker/people-failed";
pub const ADD_CALENDAR_TAG: &str = "shell/islands/calendar/picker/add";
pub const OWN_GROUP_MENU_TAG: &str = "shell/islands/calendar/picker/own_menu";
const PEOPLE_GROUP: &str = "people";
/// "Other calendars" of the account's calendar list.
const OTHER_PEOPLE_GROUP: &str = "other-people";
const SWATCH: f32 = 22.;
const SWATCH_GAP: f32 = 6.;
/// From one colour to the next.
pub const SWATCH_STEP: f32 = SWATCH + SWATCH_GAP;
pub const SWATCH_RING_TAG: &str = "shell/islands/calendar/picker/color-ring";
/// The picked colour has a ring at its edge.
const SWATCH_RING_ROOM: f32 = 3.;
const SWATCH_COLUMNS: usize = 5;
const ROW_HEIGHT: f32 = 28.;
const MINI_CELL: f32 = 30.;

pub(super) fn render(
    app: &Entity<AppState>,
    calendar_state: &Entity<CalendarState>,
    keys: &mut PickerKeys,
    window: &mut Window,
    cx: &mut Context<CalendarView>,
) -> Stateful<Div> {
    let state = calendar_state.read(cx);
    let accounts = state.calendar_accounts();
    let is_work = app.read(cx).mode.capabilities().changes_calendar();
    let people_offered = is_work && !state.people_calendars.list.on_premises;
    let kept = keys.rows_to_keep(window, cx).clone();
    let parts = picker_parts(
        calendar_state,
        state,
        &accounts,
        is_work,
        people_offered,
        &kept,
    );
    let month = mini_month(calendar_state, state);
    let list = picker_list(parts, keys, window, cx);
    let content = v_flex()
        .gap(px(4.))
        .child(
            read_heading("calendar-title", tr("calendar.view.title"))
                .text_size(theme::text_heading())
                .font_weight(FontWeight::BOLD)
                .text_color(theme::text())
                .pb(px(8.)),
        )
        .child(month)
        .child(add_calendar_row(app, calendar_state, people_offered))
        .child(list);
    div()
        .id("calendar-picker")
        .overflow_y_scroll()
        .track_scroll(&keys.scroll.handle)
        .debug_selector(|| CALENDAR_PANE_TAG.into())
        .w(px(PICKER_WIDTH))
        .flex_none()
        .h_full()
        .border_r_1()
        .border_color(theme::border())
        .bg(theme::surface())
        .px(px(12.))
        .py(px(12.))
        .child(keys.scroll.content(content))
}

fn picker_parts(
    calendar_state: &Entity<CalendarState>,
    state: &CalendarState,
    accounts: &CalendarAccounts,
    is_work: bool,
    people_offered: bool,
    kept: &KeptRows,
) -> Vec<PickerPart> {
    let prefs = &state.calendar_prefs;
    let is_expanded = |group: &str| {
        let mut expanded = state.calendar_expanded_groups.iter();
        expanded.any(|shown| shown == group)
    };
    let own = outlook_group(
        calendar_state,
        if is_work { "Outlook" } else { "Teams" },
        accounts,
        prefs.group_collapsed(OUTLOOK_GROUP),
        people_offered,
    );
    let outlook = outlook_groups(
        calendar_state,
        accounts,
        prefs.group_collapsed(OUTLOOK_GROUPS),
        is_expanded(OUTLOOK_GROUPS),
        kept,
    );
    let people = people_groups(calendar_state, accounts, &state.people_calendars, prefs);
    let not_listed = (state.people_calendars.list_failed)
        .then(|| PickerPart::Notice(people_not_listed(calendar_state).into_any_element()));
    let google = accounts.google_accounts.iter().map(|account| {
        google_group(
            calendar_state,
            accounts,
            account,
            prefs.group_collapsed(&account.id),
            is_expanded(&account.id),
            kept,
        )
    });
    let caldav = accounts.caldav_accounts.iter().map(|account| {
        let collapsed = prefs.group_collapsed(&account.id);
        caldav_group(calendar_state, accounts, account, collapsed)
    });
    let subscriptions = accounts.ics_subscriptions.iter();
    let listed_people = std::iter::once(own).chain(outlook).chain(people);
    (listed_people.map(PickerPart::Group))
        .chain(not_listed)
        .chain(google.chain(caldav).map(PickerPart::Group))
        .chain(subscriptions.map(|feed| PickerPart::Row(ics_row(calendar_state, feed))))
        .collect()
}

/// Mini month with its own month arrows; a click shows the span around that day.
fn mini_month(calendar_state: &Entity<CalendarState>, state: &CalendarState) -> Div {
    let month = state.calendar_mini_month_shown();
    let (back, forward, pick, by_key) = (
        calendar_state.clone(),
        calendar_state.clone(),
        calendar_state.clone(),
        calendar_state.clone(),
    );
    v_flex()
        .debug_selector(|| MINI_MONTH_TAG.into())
        .pb(px(8.))
        .child(
            h_flex()
                .items_center()
                .justify_between()
                .pb(px(4.))
                .child(
                    read_text(
                        "calendar-mini-title",
                        app_base::format::month_year_label(month),
                    )
                    // Said for its own arrows. The page says its days itself.
                    .when(state.calendar_mini_month_chosen(), |title| {
                        title.aria_live_polite()
                    })
                    .pl(px(4.))
                    .text_size(theme::text_label())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text()),
                )
                .child(
                    h_flex()
                        .child(
                            Button::new("calendar-mini-back")
                                .small()
                                .ghost()
                                .icon(IconName::ChevronUp)
                                .tooltip(tr("calendar.view.previous_month_short"))
                                .on_click(move |_, _, cx| {
                                    back.update(cx, |state, cx| {
                                        state.move_calendar_mini_month(-1, cx)
                                    })
                                }),
                        )
                        .child(
                            Button::new("calendar-mini-forward")
                                .small()
                                .ghost()
                                .icon(IconName::ChevronDown)
                                .tooltip(tr("calendar.view.next_month_short"))
                                .on_click(move |_, _, cx| {
                                    forward.update(cx, |state, cx| {
                                        state.move_calendar_mini_month(1, cx)
                                    })
                                }),
                        ),
                ),
        )
        .child({
            let show_week_numbers = state.calendar_prefs.show_week_numbers;
            let cell_size = if show_week_numbers { 27. } else { MINI_CELL };
            MiniMonth {
                id: "calendar-mini",
                month,
                shown: state.calendar_marked_dates(),
                first_day: state.calendar_layout().first_day,
                today: Local::now().date_naive(),
                cell_size,
                show_week_numbers,
                allowed: (Bound::Unbounded, Bound::Unbounded),
                on_pick: Rc::new(move |date, _, cx| {
                    pick.update(cx, |state, cx| state.show_calendar_date(date, cx))
                }),
                on_month: Rc::new(move |month, _, cx| {
                    by_key.update(cx, |state, cx| state.show_calendar_mini_month(month, cx))
                }),
                takes_keyboard: false,
            }
        })
}

fn add_calendar_row(
    app: &Entity<AppState>,
    calendar_state: &Entity<CalendarState>,
    people_offered: bool,
) -> Div {
    let (app, calendar_state) = (app.clone(), calendar_state.clone());
    h_flex().flex_none().w_full().h(px(ROW_HEIGHT)).child(
        Button::new("calendar-add-calendar")
            .debug_selector(|| ADD_CALENDAR_TAG.into())
            .small()
            .ghost()
            .w_full()
            .justify_start()
            .px(px(4.))
            .icon(icon(IconName::Plus, 18., theme::accent_text()))
            .label(tr("calendar.view.add_calendar"))
            .text_color(theme::accent_text())
            .dropdown_menu(move |menu, _, _| {
                let (directory, calendar_state) = (app.clone(), calendar_state.clone());
                let settings = app.clone();
                menu.when(people_offered, |menu| {
                    menu.item(
                        PopupMenuItem::new(tr("calendar.view.add_from_directory")).on_click(
                            move |_, window, cx| {
                                open_add_from_directory(
                                    directory.clone(),
                                    calendar_state.clone(),
                                    window,
                                    cx,
                                )
                            },
                        ),
                    )
                })
                .item(
                    PopupMenuItem::new(tr("calendar.view.add_other_calendar")).on_click(
                        move |_, _, cx| {
                            settings.update(cx, |state, cx| {
                                state.open_settings(SettingsSection::CalendarAccounts, cx)
                            })
                        },
                    ),
                )
            }),
    )
}

fn outlook_group(
    calendar_state: &Entity<CalendarState>,
    own_name: &str,
    accounts: &CalendarAccounts,
    collapsed: bool,
    people_offered: bool,
) -> PickerGroup {
    let on = accounts.outlook_selected;
    let others: Vec<&OutlookCalendarInfo> = accounts
        .outlook_calendars
        .iter()
        .filter(|calendar| !calendar.group && !calendar.shared)
        .collect();
    let selected: Vec<bool> = std::iter::once(on)
        .chain(others.iter().map(|calendar| calendar.selected))
        .collect();
    let check = group_check(&selected);
    let (toggle_group, toggle_own) = (calendar_state.clone(), calendar_state.clone());
    let own = PickerRow {
        id: "calendar-picker-outlook".to_owned(),
        press: Rc::new(move |cx| {
            toggle_own.update(cx, |state, cx| state.toggle_outlook_calendar_selected(cx))
        }),
        face: RowFace::Calendar(CalendarFace {
            label: own_name.to_owned(),
            note: None,
            badge: None,
            on,
            color: theme::calendar_color(0),
            menu: None,
        }),
    };
    let others = others.into_iter();
    let others = others.map(|calendar| outlook_row(calendar_state, accounts, calendar));
    PickerGroup {
        id: format!("calendar-group-{OUTLOOK_GROUP}"),
        title: tr("calendar.view.my_calendars"),
        check,
        toggle: Rc::new(move |cx| {
            toggle_group.update(cx, |state, cx| {
                state.set_outlook_calendars_selected(false, check != GroupCheck::All, cx)
            })
        }),
        fold: GroupFold::new(calendar_state, OUTLOOK_GROUP, collapsed),
        menu: people_offered.then(|| {
            let app = calendar_state.clone();
            // Always there, also before the first colleague or group.
            RowMenu::new(move |menu, _, _| menu.item(new_group_item(&app)))
                .tagged(OWN_GROUP_MENU_TAG)
        }),
        tag: None,
        rows: unless_collapsed(collapsed, std::iter::once(own).chain(others)),
    }
}

/// The calendars that a group shows. One that was unticked with the keyboard stays until the
/// keyboard leaves the list, so that neither the next key nor a click hits another calendar.
fn shown_calendars(
    selected: &[bool],
    primary: &[bool],
    expanded: bool,
    is_kept: impl Fn(usize) -> bool,
) -> Vec<usize> {
    let listed = listed_calendars(selected, primary, expanded);
    (0..selected.len())
        .filter(|index| listed.contains(index) || is_kept(*index))
        .collect()
}

fn outlook_row_id(calendar: &OutlookCalendarInfo) -> String {
    let kind = if calendar.group { "group" } else { "mailbox" };
    format!("calendar-picker-outlook-{kind}-{}", calendar.id)
}

fn unless_collapsed(collapsed: bool, rows: impl Iterator<Item = PickerRow>) -> Vec<PickerRow> {
    match collapsed {
        true => Vec::new(),
        false => rows.collect(),
    }
}

/// Microsoft 365 group calendars, listed under "Groups" as in Outlook. A user is in a group
/// for every team, so a long list shows the ones turned on until "Show all".
fn outlook_groups(
    calendar_state: &Entity<CalendarState>,
    accounts: &CalendarAccounts,
    collapsed: bool,
    expanded: bool,
    kept: &KeptRows,
) -> Option<PickerGroup> {
    let groups: Vec<&OutlookCalendarInfo> = accounts
        .outlook_calendars
        .iter()
        .filter(|calendar| calendar.group)
        .collect();
    if groups.is_empty() {
        return None;
    }
    let selected: Vec<bool> = groups.iter().map(|calendar| calendar.selected).collect();
    let check = group_check(&selected);
    let toggle_group = calendar_state.clone();
    let is_kept = |index: usize| kept.contains(outlook_row_id(groups[index]).as_str());
    let rows = (shown_calendars(&selected, &[], expanded, is_kept).into_iter())
        .map(|index| outlook_row(calendar_state, accounts, groups[index]))
        .chain(show_all_row(
            OUTLOOK_GROUPS,
            groups.len(),
            expanded,
            calendar_state,
        ));
    Some(PickerGroup {
        id: format!("calendar-group-{OUTLOOK_GROUPS}"),
        title: tr("calendar.view.outlook_groups"),
        check,
        toggle: Rc::new(move |cx| {
            toggle_group.update(cx, |state, cx| {
                state.set_outlook_calendars_selected(true, check != GroupCheck::All, cx)
            })
        }),
        fold: GroupFold::new(calendar_state, OUTLOOK_GROUPS, collapsed),
        menu: None,
        tag: None,
        rows: unless_collapsed(collapsed, rows),
    })
}

/// Colleagues from the account's calendar list, all of them as in Teams, in "People's
/// calendars", "Other calendars", the teams of the org chart and the groups the user made.
/// Calendars shared into the mailbox stand in "People's calendars" too.
fn people_groups(
    app: &Entity<CalendarState>,
    accounts: &CalendarAccounts,
    calendars: &PeopleCalendars,
    prefs: &CalendarPrefs,
) -> Vec<PickerGroup> {
    let shared: Vec<&OutlookCalendarInfo> = accounts
        .outlook_calendars
        .iter()
        .filter(|calendar| calendar.shared)
        .collect();
    let list = &with_place_for_shared(&calendars.list, !shared.is_empty());
    let colors = calendars.colors();
    let rows: Vec<_> = list.people.iter().zip(colors).collect();
    list.groups
        .iter()
        .filter(|group| shows_group(list, group) || (is_people(group) && !shared.is_empty()))
        .map(|people| {
            let shared: &[_] = if is_people(people) { &shared } else { &[] };
            let members = rows
                .iter()
                .filter(|(person, _)| person.group == people.guid);
            let selected: Vec<bool> = members
                .clone()
                .map(|(person, _)| person.selected)
                .chain(shared.iter().map(|calendar| calendar.selected))
                .collect();
            let (has_shared, only_shared) = (!shared.is_empty(), selected.len() == shared.len());
            let check = group_check(&selected);
            let key = if people.custom || people.org_team {
                people.guid.clone()
            } else if people.outlook_other {
                OTHER_PEOPLE_GROUP.to_owned()
            } else {
                PEOPLE_GROUP.to_owned()
            };
            let collapsed = prefs.group_collapsed(&key);
            let (toggle_group, toggle_id) = (app.clone(), people.guid.clone());
            let toggle = move |cx: &mut App| {
                toggle_group.update(cx, |state, cx| {
                    let on = check != GroupCheck::All;
                    if has_shared {
                        state.set_shared_calendars_selected(on, cx);
                    }
                    if !(has_shared && only_shared) {
                        state.select_people_group(&toggle_id, on, cx);
                    }
                })
            };
            let rows = members
                .map(|(person, color)| person_row(app, calendars, person, *color))
                .chain((shared.iter()).map(|calendar| outlook_row(app, accounts, calendar)));
            PickerGroup {
                id: format!("calendar-group-{key}"),
                title: group_name(people),
                check,
                toggle: Rc::new(toggle),
                fold: GroupFold::new(app, &key, collapsed),
                menu: (!people.guid.is_empty()).then(|| {
                    let (app, people, list) = (app.clone(), people.clone(), list.clone());
                    RowMenu::new(move |menu, _, _| group_menu(menu, &app, &people, &list))
                }),
                tag: group_tag(people),
                rows: unless_collapsed(collapsed, rows),
            }
        })
        .collect()
}

fn group_tag(group: &PeopleGroup) -> Option<&'static str> {
    if group.custom {
        None
    } else if group.outlook_other {
        Some(OTHER_PEOPLE_GROUP_TAG)
    } else if group.org_team {
        Some(ORG_TEAM_GROUP_TAG)
    } else {
        Some(PEOPLE_GROUP_TAG)
    }
}

/// The list of people did not load: without this, it looks like an account without people.
fn people_not_listed(app: &Entity<CalendarState>) -> Div {
    let app = app.clone();
    let source = HashMap::from([("source".to_owned(), tr("calendar.view.people_calendars"))]);
    h_flex()
        .debug_selector(|| PEOPLE_FAILED_TAG.into())
        .flex_none()
        .w_full()
        .py(px(4.))
        .px(px(4.))
        .gap(px(8.))
        .items_center()
        .text_size(theme::text_small())
        .text_color(theme::text_muted())
        .child(
            read_news(
                "calendar-people-failed",
                crate::i18n::tr_args("calendar.view.source_failed", &source),
            )
            .flex_1()
            .min_w_0(),
        )
        .child(
            Button::new("calendar-people-retry")
                .flex_none()
                .small()
                .outline()
                .label(tr("common.retry"))
                .on_click(move |_, _, cx| {
                    app.update(cx, |state, cx| state.retry_calendar_week(cx))
                }),
        )
}

fn is_people(group: &PeopleGroup) -> bool {
    !group.custom && !group.org_team && !group.outlook_other
}

/// The list has no "People's calendars" until it is read, and never for an on-premises mailbox.
fn with_place_for_shared(list: &PeopleList, has_shared: bool) -> PeopleList {
    let mut list = list.clone();
    if has_shared && !list.groups.iter().any(is_people) {
        list.groups.push(PeopleGroup::default());
    }
    list
}

/// An empty "People's calendars" shows only beside a group people can move back from.
fn shows_group(list: &PeopleList, group: &PeopleGroup) -> bool {
    let movable = |group: &PeopleGroup| group.custom || group.outlook_other;
    group.org_team
        || movable(group)
        || list.members(&group.guid).next().is_some()
        || list.groups.iter().any(movable)
}

fn group_name(group: &PeopleGroup) -> String {
    if group.custom || group.org_team {
        group.name.clone()
    } else if group.outlook_other {
        tr("calendar.view.other_calendars")
    } else {
        tr("calendar.view.people_calendars")
    }
}

fn new_group_item(app: &Entity<CalendarState>) -> PopupMenuItem {
    let app = app.clone();
    PopupMenuItem::new(tr("calendar.view.new_group"))
        .on_click(move |_, window, cx| open_group_name(app.clone(), None, window, cx))
}

/// The "..." menu of a group, in Teams' order and with Teams' rules: only a group the user made
/// has another name, and only an empty one can go.
fn group_menu(
    menu: PopupMenu,
    app: &Entity<CalendarState>,
    group: &PeopleGroup,
    list: &PeopleList,
) -> PopupMenu {
    let empty = group.others == 0 && list.members(&group.guid).next().is_none();
    let action = |key: &str, run: fn(&mut CalendarState, &str, &mut Context<CalendarState>)| {
        let (app, guid) = (app.clone(), group.guid.clone());
        PopupMenuItem::new(tr(key))
            .on_click(move |_, _, cx| app.update(cx, |state, cx| run(state, &guid, cx)))
    };
    let (rename, rename_group) = (app.clone(), group.clone());
    let (delete, delete_group) = (app.clone(), group.clone());
    menu.item(
        PopupMenuItem::new(tr("calendar.view.rename_group"))
            .disabled(!group.custom)
            .on_click(move |_, window, cx| {
                open_group_name(rename.clone(), Some(&rename_group), window, cx)
            }),
    )
    .item(
        PopupMenuItem::new(tr("calendar.view.delete_group"))
            .disabled(!group.custom || !empty)
            .on_click(move |_, window, cx| {
                confirm_delete_group(delete.clone(), &delete_group, window, cx)
            }),
    )
    .separator()
    .item(new_group_item(app))
    .item(
        action("calendar.view.arrange_by_name", |state, guid, cx| {
            state.arrange_people_by_name(guid, cx)
        })
        .disabled(group.org_team),
    )
    .separator()
    .item(
        action("calendar.view.move_up", |state, guid, cx| {
            state.step_people_group(guid, true, cx)
        })
        .disabled(!list.can_step_group(&group.guid, true)),
    )
    .item(
        action("calendar.view.move_down", |state, guid, cx| {
            state.step_people_group(guid, false, cx)
        })
        .disabled(!list.can_step_group(&group.guid, false)),
    )
}

fn person_row(
    app: &Entity<CalendarState>,
    calendars: &PeopleCalendars,
    person: &PersonCalendar,
    color: u32,
) -> PickerRow {
    let (toggle, menu_app) = (app.clone(), app.clone());
    let toggle_id = person.id.clone();
    let loading = person.selected && calendars.loading(&person.id);
    let failed = person.selected && calendars.week(&person.id).is_some_and(|week| week.failed);
    let (note, badge) = match (loading, failed) {
        (true, _) => (
            Some(tr("calendar.view.loading")),
            Some(loading_mark(person)),
        ),
        (_, true) => (
            Some(tr("calendar.view.person_not_loaded")),
            Some(failed_mark(person)),
        ),
        _ => (None, None),
    };
    let menu = {
        let (person, list) = (person.clone(), calendars.list.clone());
        RowMenu::new(move |menu, window, cx| {
            person_menu(menu, &menu_app, &person, color, &list, window, cx)
        })
    };
    PickerRow {
        id: format!("calendar-picker-person-{}", person.id),
        press: Rc::new(move |cx| {
            toggle.update(cx, |state, cx| state.toggle_person_calendar(&toggle_id, cx))
        }),
        face: RowFace::Calendar(CalendarFace {
            label: person.name.clone(),
            note,
            badge,
            on: person.selected,
            color: theme::color(color),
            menu: Some(menu),
        }),
    }
}

fn loading_mark(person: &PersonCalendar) -> AnyElement {
    div()
        .id(SharedString::from(format!(
            "calendar-person-loading-{}",
            person.id
        )))
        .debug_selector(|| PERSON_LOADING_TAG.into())
        .flex_none()
        .child(icon(IconName::Loader, 14., theme::text_muted()))
        .tooltip(|window, cx| Tooltip::new(tr("calendar.view.loading")).build(window, cx))
        .into_any_element()
}

fn failed_mark(person: &PersonCalendar) -> AnyElement {
    div()
        .id(SharedString::from(format!(
            "calendar-person-failed-{}",
            person.id
        )))
        .flex_none()
        .child(icon(IconName::TriangleAlert, 14., theme::text_muted()))
        .tooltip(|window, cx| Tooltip::new(tr("calendar.view.person_not_loaded")).build(window, cx))
        .into_any_element()
}

/// The "..." menu of a person, in Teams' order.
fn person_menu(
    menu: PopupMenu,
    app: &Entity<CalendarState>,
    person: &PersonCalendar,
    color: u32,
    list: &PeopleList,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let action = |key: &str, run: fn(&mut CalendarState, &str, &mut Context<CalendarState>)| {
        let (app, id) = (app.clone(), person.id.clone());
        PopupMenuItem::new(tr(key))
            .on_click(move |_, _, cx| app.update(cx, |state, cx| run(state, &id, cx)))
    };
    let menu = menu.item(action("calendar.view.show_this_only", |state, id, cx| {
        state.show_only_person_calendar(id, cx)
    }));
    // The org chart decides who is in a team.
    if list.in_org_team(&person.group) {
        return menu;
    }
    let menu = menu.item(action("common.remove", |state, id, cx| {
        state.remove_person_calendar(id, cx)
    }));
    let (color_app, color_person) = (app.clone(), person.clone());
    let menu = menu
        .submenu(tr("calendar.view.color"), window, cx, move |menu, _, _| {
            color_menu(menu, &color_app, &color_person, color)
        })
        .item(
            action("calendar.view.move_up", |state, id, cx| {
                state.step_person_calendar(id, true, cx)
            })
            .disabled(!list.can_step_person(&person.id, true)),
        )
        .item(
            action("calendar.view.move_down", |state, id, cx| {
                state.step_person_calendar(id, false, cx)
            })
            .disabled(!list.can_step_person(&person.id, false)),
        );
    let targets = move_targets(list, person);
    if targets.is_empty() {
        return menu;
    }
    let (move_app, move_id) = (app.clone(), person.id.clone());
    menu.submenu(
        tr("calendar.view.move_to"),
        window,
        cx,
        move |menu, _, _| {
            targets.iter().fold(menu, |menu, group| {
                let (app, id, guid) = (move_app.clone(), move_id.clone(), group.guid.clone());
                menu.item(
                    PopupMenuItem::new(group_name(group)).on_click(move |_, _, cx| {
                        app.update(cx, |state, cx| state.move_person_calendar(&id, &guid, cx))
                    }),
                )
            })
        },
    )
}

/// The groups "Move to" offers. As in Teams, "Other calendars" is not among them.
fn move_targets(list: &PeopleList, person: &PersonCalendar) -> Vec<PeopleGroup> {
    list.groups
        .iter()
        .filter(|group| group.guid != person.group && !group.outlook_other && !group.org_team)
        .cloned()
        .collect()
}

fn color_menu(
    menu: PopupMenu,
    app: &Entity<CalendarState>,
    person: &PersonCalendar,
    color: u32,
) -> PopupMenu {
    let picked = person.color;
    let (automatic, automatic_id) = (app.clone(), person.id.clone());
    let palette = Palette::new(app, person);
    let (drawn, by_side_key, by_enter) = (palette.clone(), palette.clone(), palette);
    let (custom, custom_person) = (app.clone(), person.clone());
    menu.item(
        PopupMenuItem::new(tr("calendar.view.color_automatic"))
            .checked(picked.is_none())
            .on_click(move |_, _, cx| {
                automatic.update(cx, |state, cx| {
                    state.color_person_calendar(&automatic_id, None, cx)
                })
            }),
    )
    .item(
        PopupMenuItem::element_when_highlighted(move |is_highlighted, window, _| {
            drawn.mark(is_highlighted, window);
            drawn.draw()
        })
        .aria_label(tr("calendar.view.color"))
        .on_side_keys(move |direction, window, _| by_side_key.step(direction, window))
        // Closes the menu also after a swatch took the click.
        .on_click(move |_, window, cx| by_enter.pick_marked(window, cx)),
    )
    .item(
        PopupMenuItem::new(tr("calendar.view.color_custom"))
            .checked(picked.is_some_and(|picked| !PERSON_COLORS.contains(&picked)))
            .on_click(move |_, window, cx| {
                open_custom_color(custom.clone(), &custom_person, color, window, cx)
            }),
    )
}

/// The colours in the menu of a person, one row of the menu: the side keys go from one to the
/// next, and Enter picks.
#[derive(Clone)]
struct Palette {
    app: Entity<CalendarState>,
    person: String,
    picked: Option<u32>,
    /// The colour for the keyboard, by its place.
    at: Rc<Cell<usize>>,
    /// Whether that colour has the ring: from a key on until the row is left.
    is_marked: Rc<Cell<bool>>,
}

impl Palette {
    fn new(app: &Entity<CalendarState>, person: &PersonCalendar) -> Self {
        let picked = |color: &u32| Some(*color) == person.color;
        let start = PERSON_COLORS.iter().position(picked).unwrap_or(0);
        Palette {
            app: app.clone(),
            person: person.id.clone(),
            picked: person.color,
            at: Rc::new(Cell::new(start)),
            is_marked: Rc::default(),
        }
    }

    /// The first key only shows the ring when the pointer went to the row.
    fn step(&self, direction: f32, window: &mut Window) {
        window.refresh();
        if !self.is_marked.get() {
            return;
        }
        let by = if direction < 0. { -1 } else { 1 };
        let to = self.at.get().saturating_add_signed(by);
        self.at.set(to.min(PERSON_COLORS.len() - 1));
    }

    /// Not for a click beside the colours.
    fn pick_marked(&self, window: &Window, cx: &mut App) {
        if self.is_marked.get() && window.last_input_was_keyboard() {
            self.pick(PERSON_COLORS[self.at.get()], cx);
        }
    }

    fn pick(&self, color: u32, cx: &mut App) {
        self.app.update(cx, |state, cx| {
            state.color_person_calendar(&self.person, Some(color), cx)
        });
    }

    fn mark(&self, is_highlighted: bool, window: &Window) {
        let has_ring = self.is_marked.get() || window.last_input_was_keyboard();
        self.is_marked.set(is_highlighted && has_ring);
    }

    fn draw(&self) -> Div {
        let marked = (self.is_marked.get()).then(|| PERSON_COLORS[self.at.get()]);
        let said = marked.map(|color| announcement("calendar-color-said", color_name(color)));
        v_flex()
            .py(px(4.))
            .gap(px(SWATCH_GAP))
            .children(PERSON_COLORS.chunks(SWATCH_COLUMNS).map(|line| {
                let swatches = line.iter();
                h_flex()
                    .gap(px(SWATCH_GAP))
                    .children(swatches.map(|color| self.swatch(*color, marked == Some(*color))))
            }))
            .children(said)
    }

    fn swatch(&self, color: u32, is_marked: bool) -> Stateful<Div> {
        let is_picked = self.picked == Some(color);
        let palette = self.clone();
        div()
            .id(SharedString::from(format!("calendar-color-{color:06x}")))
            .relative()
            .size(px(SWATCH))
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            // The picked colour stands in a ring.
            .when(is_picked, |swatch| swatch.bg(theme::text()))
            .hover(|swatch| swatch.opacity(0.85))
            .child(
                div()
                    .size(px(SWATCH - 4.))
                    .rounded_full()
                    .bg(theme::color(color)),
            )
            .when(is_marked, |swatch| {
                swatch.child(round_ring(SWATCH_RING_TAG, SWATCH_RING_ROOM))
            })
            .button_named(color_name(color))
            .aria_toggled(is_picked.into())
            .on_press_in_menu(move |_, cx| palette.pick(color, cx))
    }
}

fn color_name(color: u32) -> String {
    format!("{} #{color:06x}", tr("calendar.view.color"))
}

fn outlook_row(
    calendar_state: &Entity<CalendarState>,
    accounts: &CalendarAccounts,
    calendar: &OutlookCalendarInfo,
) -> PickerRow {
    let toggle = calendar_state.clone();
    let (calendar_id, group) = (calendar.id.clone(), calendar.group);
    // Turned on but refused for lack of permission: say why its events are missing.
    let no_access = calendar.selected && calendar.no_access;
    let color = outlook_calendar_index(accounts, &calendar.id, calendar.group)
        .map_or_else(theme::accent, theme::calendar_color);
    let badge = no_access.then(|| {
        div()
            .flex_none()
            .text_size(theme::text_caption())
            .text_color(theme::text_muted())
            .child(tr("calendar.view.outlook_no_access"))
            .into_any_element()
    });
    PickerRow {
        id: outlook_row_id(calendar),
        press: Rc::new(move |cx| {
            toggle.update(cx, |state, cx| {
                state.toggle_other_outlook_calendar(&calendar_id, group, cx)
            });
        }),
        face: RowFace::Calendar(CalendarFace {
            label: calendar.name.clone(),
            note: no_access.then(|| tr("calendar.view.outlook_no_access")),
            badge,
            on: calendar.selected,
            color,
            menu: None,
        }),
    }
}

/// "Show all" / "Show fewer" under a long group.
fn show_all_row(
    group_id: &str,
    calendars: usize,
    expanded: bool,
    calendar_state: &Entity<CalendarState>,
) -> Option<PickerRow> {
    if !offers_show_all(calendars) {
        return None;
    }
    let (app, group) = (calendar_state.clone(), group_id.to_owned());
    Some(PickerRow {
        id: format!("calendar-show-all-{group_id}"),
        press: Rc::new(move |cx| {
            app.update(cx, |state, cx| {
                state.toggle_calendar_group_expanded(&group, cx)
            })
        }),
        face: RowFace::ShowAll(tr(match expanded {
            true => "calendar.view.show_fewer",
            false => "calendar.view.show_all",
        })),
    })
}

fn google_group(
    calendar_state: &Entity<CalendarState>,
    accounts: &CalendarAccounts,
    account: &GoogleAccount,
    collapsed: bool,
    expanded: bool,
    kept: &KeptRows,
) -> PickerGroup {
    let selected: Vec<bool> = account
        .calendars
        .iter()
        .map(|calendar| calendar.selected)
        .collect();
    let primary: Vec<bool> = account
        .calendars
        .iter()
        .map(|calendar| calendar.primary)
        .collect();
    let check = group_check(&selected);
    let (toggle_group, group_id) = (calendar_state.clone(), account.id.clone());
    let google_row = |index: usize| {
        let calendar = &account.calendars[index];
        let toggle = calendar_state.clone();
        let (account_id, calendar_id) = (account.id.clone(), calendar.id.clone());
        let color = google_calendar_index(accounts, &account.id, &calendar.id)
            .map_or_else(theme::accent, theme::calendar_color);
        PickerRow {
            id: format!("calendar-picker-{}-{}", account.id, calendar.id),
            press: Rc::new(move |cx| {
                toggle.update(cx, |state, cx| {
                    state.toggle_google_calendar_selected(&account_id, &calendar_id, cx)
                });
            }),
            face: RowFace::Calendar(CalendarFace {
                label: calendar.summary.clone(),
                note: None,
                badge: None,
                on: calendar.selected,
                color,
                menu: None,
            }),
        }
    };
    let row_id = |calendar: &str| format!("calendar-picker-{}-{calendar}", account.id);
    let is_kept = |index: usize| kept.contains(row_id(&account.calendars[index].id).as_str());
    let listed = shown_calendars(&selected, &primary, expanded, is_kept);
    let rows = (listed.into_iter()).map(google_row).chain(show_all_row(
        &account.id,
        account.calendars.len(),
        expanded,
        calendar_state,
    ));
    PickerGroup {
        id: format!("calendar-group-{}", account.id),
        title: account.email.clone(),
        check,
        toggle: Rc::new(move |cx| {
            toggle_group.update(cx, |state, cx| {
                state.set_google_account_selected(&group_id, check != GroupCheck::All, cx)
            })
        }),
        fold: GroupFold::new(calendar_state, &account.id, collapsed),
        menu: None,
        tag: None,
        rows: unless_collapsed(collapsed, rows),
    }
}

fn caldav_group(
    calendar_state: &Entity<CalendarState>,
    accounts: &CalendarAccounts,
    account: &CalDavAccount,
    collapsed: bool,
) -> PickerGroup {
    let selected: Vec<bool> = account
        .calendars
        .iter()
        .map(|calendar| calendar.selected)
        .collect();
    let check = group_check(&selected);
    let (toggle_group, group_id) = (calendar_state.clone(), account.id.clone());
    let caldav_row = |calendar: &CalDavCalendarInfo| {
        let toggle = calendar_state.clone();
        let (account_id, calendar_id) = (account.id.clone(), calendar.id.clone());
        PickerRow {
            id: format!("calendar-picker-caldav-{}-{}", account.id, calendar.id),
            press: Rc::new(move |cx| {
                toggle.update(cx, |state, cx| {
                    state.toggle_caldav_calendar_selected(&account_id, &calendar_id, cx)
                });
            }),
            face: RowFace::Calendar(CalendarFace {
                label: calendar.summary.clone(),
                note: None,
                badge: None,
                on: calendar.selected,
                color: theme::calendar_color(caldav_color_index(accounts, &calendar.id)),
                menu: None,
            }),
        }
    };
    PickerGroup {
        id: format!("calendar-group-caldav-{}", account.id),
        title: format!("CalDAV · {}", account.display_name),
        check,
        toggle: Rc::new(move |cx| {
            toggle_group.update(cx, |state, cx| {
                state.set_caldav_account_selected(&group_id, check != GroupCheck::All, cx)
            })
        }),
        fold: GroupFold::new(calendar_state, &account.id, collapsed),
        menu: None,
        tag: None,
        rows: unless_collapsed(collapsed, account.calendars.iter().map(caldav_row)),
    }
}

/// The CalDAV calendars take their colours after Outlook and the Google calendars.
fn caldav_color_index(accounts: &CalendarAccounts, calendar: &str) -> usize {
    let google = accounts.google_accounts.iter();
    let google: usize = google.map(|account| account.calendars.len()).sum();
    let mut caldav = (accounts.caldav_accounts.iter()).flat_map(|account| &account.calendars);
    let place = caldav.position(|listed| listed.id == calendar);
    1 + google + place.unwrap_or(0)
}

fn ics_row(calendar_state: &Entity<CalendarState>, subscription: &IcsSubscription) -> PickerRow {
    let toggle = calendar_state.clone();
    let id = subscription.id.clone();
    PickerRow {
        id: format!("calendar-picker-ics-{}", subscription.id),
        press: Rc::new(move |cx| {
            toggle.update(cx, |state, cx| {
                state.toggle_ics_subscription_selected(&id, cx)
            })
        }),
        face: RowFace::Calendar(CalendarFace {
            label: subscription.summary.clone(),
            note: None,
            badge: None,
            on: subscription.selected,
            color: theme::calendar_color(8),
            menu: None,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        PeopleGroup, PeopleList, PersonCalendar, is_people, move_targets, shows_group,
        with_place_for_shared,
    };

    #[test]
    fn nobody_is_moved_to_other_calendars() {
        let group = |guid: &str, custom, outlook_other| PeopleGroup {
            guid: guid.to_owned(),
            custom,
            outlook_other,
            ..PeopleGroup::default()
        };
        let person = |id: &str, group: &str| PersonCalendar {
            id: id.to_owned(),
            name: id.to_owned(),
            email: format!("{id}@example.com"),
            color: None,
            selected: false,
            group: group.to_owned(),
            order: String::new(),
        };
        let list = PeopleList {
            groups: vec![
                group("people", false, false),
                group("other", false, true),
                group("team", true, false),
            ],
            people: vec![person("mara", "people"), person("sofia", "other")],
            ..PeopleList::default()
        };
        let targets = |index: usize| -> Vec<String> {
            let targets = move_targets(&list, &list.people[index]);
            targets.into_iter().map(|group| group.guid).collect()
        };
        assert_eq!(targets(0), ["team"]);
        assert_eq!(targets(1), ["people", "team"]);

        let mut org = group("org", false, false);
        org.org_team = true;
        let mut list = PeopleList {
            groups: vec![org, group("people", false, false)],
            people: vec![person("lea", "org")],
            ..PeopleList::default()
        };
        assert!(move_targets(&list, &person("mara", "people")).is_empty());
        let shown = |list: &PeopleList| -> Vec<bool> {
            let groups = list.groups.iter();
            groups.map(|group| shows_group(list, group)).collect()
        };
        assert_eq!(shown(&list), [true, false]);
        list.people.push(person("mara", "people"));
        assert_eq!(shown(&list), [true, true]);

        assert_eq!(with_place_for_shared(&list, true), list);
        let unread = PeopleList::default();
        assert_eq!(with_place_for_shared(&unread, false), unread);
        assert!(is_people(&with_place_for_shared(&unread, true).groups[0]));
    }
}
