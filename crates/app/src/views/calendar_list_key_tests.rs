//! The keyboard in the list beside the calendar, and in the small month.

use app_calendar::views::calendar_picker::{SWATCH_RING_TAG, SWATCH_STEP};
use app_calendar::views::picker_rows::PICKER_CURSOR_TAG;
use app_calendar_state::people_calendars::PERSON_COLORS;
use app_calendar_state::{CalendarState, calendar};
use app_ui_kit::spoken::open_words;
use chrono::NaiveDate;
use gpui_kit::{Entity, Modifiers, Pixels, TestAppContext, VisualTestContext, point, px, size};
use store::OutlookCalendarInfo;

use super::calendar_speech_tests::{calendar_page, change_calendar};
use super::calls_page_key_tests::{focused_name, names, press_key, tab_to, tab_to_name};
use super::chat_list_speech_tests::{
    node, nodes, row_with_the_keyboard, rows_until_the_end, spoken_texts,
};
use super::held_enter_tests::hold_enter;
use crate::app_state::AppState;
use crate::i18n::locale_test_lock;
use crate::layout_guard::frames::collect;

const PICKER: &str = app_calendar::views::calendar_picker::CALENDAR_PANE_TAG;

/// From the ring around a header to its chevron.
const CHEVRON_START: Pixels = px(12.);

fn calendars(cx: &mut TestAppContext) -> (VisualTestContext, Entity<AppState>) {
    let (mut visual, app) = calendar_page(cx);
    tab_to(&mut visual, PICKER_CURSOR_TAG);
    (visual, app)
}

fn row(visual: &mut VisualTestContext) -> String {
    row_with_the_keyboard(visual).1
}

fn go_to(visual: &mut VisualTestContext, name: &str) {
    for _ in 0..40 {
        if row(visual) == name {
            return;
        }
        visual.simulate_keystrokes("down");
    }
    panic!("the keys don't reach {name}");
}

/// A header says whether it is open, except on Windows, which says it itself.
fn header(title: &str, open: bool) -> String {
    match open_words(open) {
        words if words.is_empty() => title.to_owned(),
        words => format!("{title}, {words}"),
    }
}

fn is_ticked(visual: &mut VisualTestContext, name: &str) -> bool {
    node(visual, "CheckBox", name)["toggled"] == "True"
}

fn read<T>(
    visual: &mut VisualTestContext,
    app: &Entity<AppState>,
    read: impl FnOnce(&CalendarState) -> T,
) -> T {
    visual.update(|_, cx| read(calendar(app, cx).read(cx)))
}

#[gpui_kit::test]
fn the_arrow_keys_go_through_all_groups_and_calendars(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = calendars(cx);
    let down = names(&rows_until_the_end(&mut visual, "down"));
    let boxes = nodes(&mut visual, "CheckBox", "").len();
    let more = nodes(&mut visual, "Button", "Show").len();
    assert!(boxes > 10, "{boxes}");
    assert!(down.len() >= boxes, "{down:?}");
    assert!(down.len() <= boxes + more, "{down:?}");
    let mut up = names(&rows_until_the_end(&mut visual, "up"));
    up.reverse();
    assert_eq!(up, down);
}

#[gpui_kit::test]
fn enter_and_space_tick_a_calendar(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = calendars(cx);
    go_to(&mut visual, "Priya Nair");
    for (key, ticked) in [("enter", true), ("space", false)] {
        press_key(&mut visual, key);
        collect(&mut visual, None);
        assert_eq!(is_ticked(&mut visual, "Priya Nair"), ticked, "{key}");
        assert!(row(&mut visual).starts_with("Priya Nair"));
    }
}

#[gpui_kit::test]
fn the_side_keys_fold_a_group(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = calendars(cx);
    let (open, closed) = (
        header("People's calendars", true),
        header("People's calendars", false),
    );
    go_to(&mut visual, "Priya Nair");
    visual.simulate_keystrokes("left");
    assert_eq!(row(&mut visual), open, "from a calendar to its header");
    visual.simulate_keystrokes("left");
    assert_eq!(row(&mut visual), closed);
    assert!(nodes(&mut visual, "CheckBox", "Priya Nair").is_empty());
    visual.simulate_keystrokes("left");
    assert_eq!(row(&mut visual), closed, "it stays closed");
    visual.simulate_keystrokes("right");
    assert_eq!(row(&mut visual), open);
    assert_eq!(nodes(&mut visual, "CheckBox", "Priya Nair").len(), 1);
}

#[gpui_kit::test]
fn the_menu_of_a_calendar_opens_with_both_keys(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = calendars(cx);
    visual.update(|window, _| window.activate_window());
    go_to(&mut visual, "Priya Nair");
    visual.simulate_keystrokes("shift-f10");
    visual.run_until_parked();
    collect(&mut visual, None);
    assert_eq!(nodes(&mut visual, "MenuItem", "Show this only").len(), 1);
    press_key(&mut visual, "escape");
    assert_eq!(row(&mut visual), "Priya Nair");

    press_key(&mut visual, "tab");
    assert_eq!(focused_name(&mut visual), "More actions, Priya Nair");
    press_key(&mut visual, "enter");
    assert_eq!(nodes(&mut visual, "MenuItem", "Show this only").len(), 1);
    press_key(&mut visual, "escape");
    assert_eq!(focused_name(&mut visual), "More actions, Priya Nair");
    press_key(&mut visual, "shift-tab");
    assert_eq!(row(&mut visual), "Priya Nair");
}

#[gpui_kit::test]
fn the_keys_go_on_from_a_clicked_calendar(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = calendars(cx);
    go_to(&mut visual, "Priya Nair");
    let below = visual.debug_bounds(PICKER_CURSOR_TAG).unwrap();
    visual.simulate_keystrokes("home");
    visual.run_until_parked();
    visual.simulate_click(below.center(), Modifiers::default());
    collect(&mut visual, None);
    assert!(is_ticked(&mut visual, "Priya Nair"));
    assert!(row(&mut visual).starts_with("Priya Nair"));
}

#[gpui_kit::test]
fn the_calendar_with_the_keyboard_is_in_view(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = calendars(cx);
    visual.simulate_resize(size(px(1400.), px(420.)));
    visual.run_until_parked();
    for key in ["end", "home", "down", "end", "up"] {
        visual.simulate_keystrokes(key);
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear(cx));
        let ring = visual.debug_bounds(PICKER_CURSOR_TAG).expect("a ring");
        let pane = visual.debug_bounds(PICKER).unwrap();
        assert!(
            ring.top() >= pane.top() && ring.bottom() <= pane.bottom(),
            "{key}: {ring:?} {pane:?}"
        );
    }
}

fn mini_month(visual: &mut VisualTestContext, app: &Entity<AppState>) -> NaiveDate {
    read(visual, app, CalendarState::calendar_mini_month_shown)
}

fn day(month: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, month, day).unwrap()
}

#[gpui_kit::test]
fn the_keys_go_from_day_to_day_in_the_small_month(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = calendar_page(cx);
    tab_to_name(&mut visual, "November 2026");
    assert_eq!(row(&mut visual), "Monday, November 16, 2026");
    for (key, name) in [
        ("right", "Tuesday, November 17, 2026"),
        ("down", "Tuesday, November 24, 2026"),
        ("home", "Sunday, November 22, 2026"),
        ("end", "Saturday, November 28, 2026"),
        ("left", "Friday, November 27, 2026"),
        ("pageup", "Tuesday, October 27, 2026"),
        ("down", "Tuesday, November 3, 2026"),
        ("up", "Tuesday, October 27, 2026"),
        ("pagedown", "Friday, November 27, 2026"),
        ("down", "Friday, December 4, 2026"),
    ] {
        visual.simulate_keystrokes(key);
        assert_eq!(row(&mut visual), name, "{key}");
    }
    assert_eq!(mini_month(&mut visual, &app), day(12, 1));
    assert!(!shows(&mut visual, &app, day(12, 4)), "not before Enter");
    press_key(&mut visual, "enter");
    assert!(shows(&mut visual, &app, day(12, 4)));
    assert_eq!(row(&mut visual), "Friday, December 4, 2026");
}

#[gpui_kit::test]
fn the_small_month_starts_again_at_the_shown_days(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = calendar_page(cx);
    visual.update(|window, _| window.activate_window());
    tab_to_name(&mut visual, "November 2026");
    visual.simulate_keystrokes("down");
    assert_eq!(row(&mut visual), "Monday, November 23, 2026");
    visual.deactivate_window();
    visual.update(|window, _| window.activate_window());
    collect(&mut visual, None);
    assert_eq!(row(&mut visual), "Monday, November 23, 2026");
    for key in ["tab", "shift-tab"] {
        press_key(&mut visual, key);
        collect(&mut visual, None);
    }
    assert_eq!(row(&mut visual), "Monday, November 16, 2026");
}

fn shows(visual: &mut VisualTestContext, app: &Entity<AppState>, day: NaiveDate) -> bool {
    read(visual, app, |state| {
        state.calendar_marked_dates().contains(&day)
    })
}

/// The button with the days of the page, which opens a small month while the list is hidden.
fn open_date_picker(visual: &mut VisualTestContext, app: &Entity<AppState>) {
    change_calendar(visual, app, |state, cx| {
        state.update_calendar_prefs(|prefs| prefs.pane_hidden = true, cx)
    });
    visual.update(|window, _| window.activate_window());
    let buttons = nodes(visual, "Button", "").into_iter();
    let title = buttons
        .filter_map(|button| button["label"].as_str().map(str::to_owned))
        .find(|name| name.contains("2026") && name.contains("16"));
    tab_to_name(visual, &title.expect("the title of the page"));
    press_key(visual, "enter");
    collect(visual, None);
}

fn is_date_picker_open(visual: &mut VisualTestContext) -> bool {
    !nodes(visual, "Group", "November 2026").is_empty()
}

#[gpui_kit::test]
fn the_date_picker_opens_at_its_days_and_enter_picks_one(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = calendar_page(cx);
    open_date_picker(&mut visual, &app);
    assert_eq!(row(&mut visual), "Monday, November 16, 2026");
    visual.simulate_keystrokes("down down");
    assert_eq!(row(&mut visual), "Monday, November 30, 2026");
    press_key(&mut visual, "enter");
    collect(&mut visual, None);
    assert!(shows(&mut visual, &app, day(11, 30)));
    assert!(!is_date_picker_open(&mut visual));
    assert!(focused_name(&mut visual).contains("30"), "the title again");
}

#[gpui_kit::test]
fn a_held_enter_does_not_open_the_date_picker_again(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = calendar_page(cx);
    open_date_picker(&mut visual, &app);
    hold_enter(&mut visual);
    collect(&mut visual, None);
    assert!(!is_date_picker_open(&mut visual));
}

/// Opens the colours of the first person with the keyboard, on the row of the colours.
fn colors(visual: &mut VisualTestContext) {
    go_to(visual, "Priya Nair");
    visual.simulate_keystrokes("shift-f10");
    visual.run_until_parked();
    collect(visual, None);
    go_to(visual, "Color");
    visual.simulate_keystrokes("right");
    collect(visual, None);
    assert_eq!(row(visual), "Automatic");
}

fn is_menu_open(visual: &mut VisualTestContext) -> bool {
    !nodes(visual, "MenuItem", "").is_empty()
}

fn color_of(visual: &mut VisualTestContext, app: &Entity<AppState>, name: &str) -> Option<u32> {
    read(visual, app, |state| {
        let people = &state.people_calendars.list.people;
        let person = people.iter().find(|person| person.name == name);
        person.and_then(|person| person.color)
    })
}

#[gpui_kit::test]
fn a_colour_is_picked_with_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = calendars(cx);
    colors(&mut visual);
    assert!(visual.debug_bounds(SWATCH_RING_TAG).is_none());
    visual.simulate_keystrokes("down");
    collect(&mut visual, None);
    assert!(visual.debug_bounds(SWATCH_RING_TAG).is_some());
    for key in ["right", "right", "left", "right"] {
        press_key(&mut visual, key);
    }
    collect(&mut visual, None);
    let said = spoken_texts(&mut visual);
    let said = said.iter().find(|text| text.starts_with("Color #"));
    let said = said.expect("the colour is said").clone();
    press_key(&mut visual, "enter");
    collect(&mut visual, None);
    let color = color_of(&mut visual, &app, "Priya Nair").expect("a colour");
    assert_eq!(said, format!("Color #{color:06x}"));
    assert!(!is_menu_open(&mut visual));
    assert_eq!(row(&mut visual), "Priya Nair");
}

#[gpui_kit::test]
fn the_ring_goes_when_the_keyboard_leaves_the_colours(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = calendars(cx);
    colors(&mut visual);
    visual.simulate_keystrokes("down right down");
    collect(&mut visual, None);
    assert!(visual.debug_bounds(SWATCH_RING_TAG).is_none());
}

#[gpui_kit::test]
fn a_moved_pointer_leaves_the_ring_at_its_colour(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = calendars(cx);
    colors(&mut visual);
    visual.simulate_keystrokes("down right");
    collect(&mut visual, None);
    visual.simulate_mouse_move(point(px(900.), px(600.)), None, Modifiers::default());
    collect(&mut visual, None);
    press_key(&mut visual, "enter");
    collect(&mut visual, None);
    assert_eq!(
        color_of(&mut visual, &app, "Priya Nair"),
        Some(PERSON_COLORS[1])
    );
}

#[gpui_kit::test]
fn a_click_picks_only_the_colour_below_it(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = calendars(cx);
    colors(&mut visual);
    visual.simulate_keystrokes("down");
    collect(&mut visual, None);
    let first = visual.debug_bounds(SWATCH_RING_TAG).expect("a ring");
    let from_first = |steps: f32| first.center() + point(px(steps * SWATCH_STEP), px(0.));
    visual.simulate_click(from_first(1.5), Modifiers::default());
    collect(&mut visual, None);
    assert_eq!(color_of(&mut visual, &app, "Priya Nair"), None);
    assert!(!is_menu_open(&mut visual));

    colors(&mut visual);
    visual.simulate_click(from_first(2.), Modifiers::default());
    collect(&mut visual, None);
    assert_eq!(
        color_of(&mut visual, &app, "Priya Nair"),
        Some(PERSON_COLORS[2])
    );
    assert!(!is_menu_open(&mut visual));
}

#[gpui_kit::test]
fn the_keyboard_stays_in_the_list_when_a_person_is_removed(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = calendars(cx);
    visual.update(|window, _| window.activate_window());
    go_to(&mut visual, "Priya Nair");
    for key in ["tab", "enter"] {
        press_key(&mut visual, key);
    }
    go_to(&mut visual, "Remove");
    press_key(&mut visual, "enter");
    visual.run_until_parked();
    collect(&mut visual, None);
    assert!(nodes(&mut visual, "CheckBox", "Priya Nair").is_empty());
    visual.simulate_keystrokes("down");
    let after = row(&mut visual);
    visual.simulate_keystrokes("down");
    assert_ne!(row(&mut visual), after, "the arrow keys still go on");
}

#[gpui_kit::test]
fn the_keyboard_stays_in_the_list_when_a_click_folds_the_group(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = calendars(cx);
    visual.update(|window, _| window.activate_window());
    go_to(&mut visual, &header("People's calendars", true));
    let title = visual.debug_bounds(PICKER_CURSOR_TAG).unwrap();
    let chevron = point(title.left() + CHEVRON_START, title.center().y);
    go_to(&mut visual, "Priya Nair");
    press_key(&mut visual, "tab");
    assert_eq!(focused_name(&mut visual), "More actions, Priya Nair");

    visual.simulate_click(chevron, Modifiers::default());
    collect(&mut visual, None);
    assert!(nodes(&mut visual, "CheckBox", "Priya Nair").is_empty());
    assert_eq!(row(&mut visual), header("People's calendars", false));
    visual.simulate_keystrokes("up");
    assert_ne!(row(&mut visual), header("People's calendars", false));

    // The "..." of the group itself stays, and the keyboard with it.
    go_to(&mut visual, &header("People's calendars", false));
    press_key(&mut visual, "tab");
    assert_eq!(
        focused_name(&mut visual),
        "More actions, People's calendars"
    );
    for _ in 0..2 {
        visual.simulate_click(chevron, Modifiers::default());
        collect(&mut visual, None);
        assert_eq!(
            focused_name(&mut visual),
            "More actions, People's calendars"
        );
    }
}

#[gpui_kit::test]
fn the_button_of_a_group_gets_the_keyboard_after_a_click_folded_it(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = calendars(cx);
    visual.update(|window, _| window.activate_window());
    go_to(&mut visual, &header("People's calendars", true));
    let title = visual.debug_bounds(PICKER_CURSOR_TAG).unwrap();
    let chevron = point(title.left() + CHEVRON_START, title.center().y);
    go_to(&mut visual, "Priya Nair");
    for _ in 0..2 {
        press_key(&mut visual, "tab");
    }
    visual.simulate_click(chevron, Modifiers::default());
    collect(&mut visual, None);
    press_key(&mut visual, "shift-tab");
    assert_eq!(
        focused_name(&mut visual),
        "More actions, People's calendars"
    );
}

#[gpui_kit::test]
fn a_calendar_stays_in_a_short_list_while_it_has_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = calendars(cx);
    let clubs = (1..=8).map(|place| {
        let name = format!("Club {place}");
        let mut club = OutlookCalendarInfo::new(name.clone(), name, true);
        club.selected = place <= 3;
        club
    });
    let store = app.read_with(&visual, |state, _| state.store.clone());
    change_calendar(&mut visual, &app, |state, cx| {
        let mut accounts = state.calendar_accounts();
        accounts.outlook_calendars.extend(clubs);
        store::save_calendar_accounts(&store, &accounts).unwrap();
        cx.notify();
    });
    go_to(&mut visual, "Club 2");
    for ticked in [false, true, false] {
        press_key(&mut visual, "space");
        collect(&mut visual, None);
        assert!(row(&mut visual).starts_with("Club 2"));
        assert_eq!(is_ticked(&mut visual, "Club 2"), ticked);
    }
    visual.simulate_keystrokes("down");
    visual.run_until_parked();
    let below = visual.debug_bounds(PICKER_CURSOR_TAG).unwrap().center();
    visual.simulate_keystrokes("up");
    visual.run_until_parked();
    visual.simulate_click(below, Modifiers::default());
    collect(&mut visual, None);
    assert!(!is_ticked(&mut visual, "Club 3"), "the click counts");

    visual.update(|window, cx| window.blur(cx));
    collect(&mut visual, None);
    assert_eq!(nodes(&mut visual, "CheckBox", "Club").len(), 1);
}
