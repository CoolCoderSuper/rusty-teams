//! The keyboard at the top of a chat: its people and the pinned message.

use std::collections::BTreeSet;

use gpui_kit::{AccessibleAction, Entity, TestAppContext, VisualTestContext};

use super::app_hooks::PopOutTarget;
use super::call_key_tests::{bring_to_front, is_seen, place_of_keyboard};
use super::calls_page_key_tests::{focused_name, press_key, tab_to_name};
use super::chat_list_speech_tests::{change, node, nodes, press};
use super::chat_pop_out::pop_out;
use super::message_speech_tests::opened;
use crate::app_state::{AppState, Selection};
use crate::i18n::locale_test_lock;

const CHAT: &str = "demo-chat-release";
const PEOPLE_LIST_TAG: &str = "chat-members-popup/list";
const UNPIN: &str = "Unpin for everyone";

fn open_chat(cx: &mut TestAppContext) -> (VisualTestContext, Entity<AppState>) {
    let (mut visual, app) = opened(cx, Selection::Chat(CHAT.into()), 1280.);
    bring_to_front(&mut visual);
    (visual, app)
}

fn with_people(visual: &mut VisualTestContext, app: &Entity<AppState>, count: usize) {
    change(visual, app, |state, _| {
        let mut chats = state.sidebar.chats.iter_mut();
        let chat = chats.find(|chat| chat.id == CHAT).unwrap();
        let people = (0..count).map(|index| store::MemberRecord {
            user_id: Some(format!("guard-person-{index}")),
            display_name: format!("Person {index}"),
        });
        chat.members.extend(people);
    });
}

fn open_people(visual: &mut VisualTestContext) {
    let button = node(visual, "Button", "View and add participants");
    tab_to_name(visual, button["label"].as_str().unwrap());
    press_key(visual, "enter");
    node(visual, "Dialog", "View and add participants");
}

#[gpui_kit::test]
fn tab_reaches_the_people_of_a_chat_and_what_can_be_done(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = open_chat(cx);
    with_people(&mut visual, &app, 12);
    open_people(&mut visual);
    let mut reached = BTreeSet::new();
    for _ in 0..50 {
        visual.simulate_keystrokes("tab");
        let name = focused_name(&mut visual);
        let stop = place_of_keyboard(&mut visual);
        assert!(
            is_seen(&mut visual, stop) || !name.starts_with("Remove"),
            "{name}"
        );
        if name.contains("Person") {
            let list = visual.debug_bounds(PEOPLE_LIST_TAG).unwrap();
            let is_in_view = stop.top() >= list.top() && stop.bottom() <= list.bottom();
            assert!(is_in_view, "{name}: {stop:?} in {list:?}");
        }
        reached.insert(name);
    }
    let people =
        (0..12).flat_map(|index| [format!("Person {index}"), format!("Remove Person {index}")]);
    let others = ["Add people", "Leave"].map(str::to_owned);
    let missed: Vec<_> = people
        .chain(others)
        .filter(|name| !reached.contains(name))
        .collect();
    assert!(missed.is_empty(), "{missed:?}");
}

#[gpui_kit::test]
fn enter_on_a_person_of_a_chat_opens_the_chat_with_them(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = open_chat(cx);
    open_people(&mut visual);
    let person = node(&mut visual, "Button", "Priya Nair");
    tab_to_name(&mut visual, person["label"].as_str().unwrap());
    press_key(&mut visual, "enter");
    assert!(nodes(&mut visual, "Dialog", "View and add").is_empty());
    let selection = app.read_with(&visual, |state, _| state.selection.clone());
    assert_eq!(selection, Some(Selection::Chat("demo-chat-priya".into())));
    assert_eq!(focused_name(&mut visual), "Type a message");
}

#[gpui_kit::test]
fn the_pinned_message_is_reached_and_unpinned_with_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = open_chat(cx);
    let banner = node(&mut visual, "Group", "Pinned, ");
    tab_to_name(&mut visual, banner["label"].as_str().unwrap());
    visual.simulate_keystrokes("tab");
    assert_eq!(focused_name(&mut visual), UNPIN);
    let button = place_of_keyboard(&mut visual);
    assert!(is_seen(&mut visual, button));
    press_key(&mut visual, "enter");
    assert!(nodes(&mut visual, "Group", "Pinned, ").is_empty());
    assert_eq!(focused_name(&mut visual), "Messages");
}

fn pin_another_message(visual: &mut VisualTestContext, app: &Entity<AppState>) {
    change(visual, app, |state, cx| {
        let pinned = state.pinned_messages(CHAT)[0].message_id.clone();
        let messages = state.store.messages(CHAT, None, 5).unwrap();
        let mut others = messages.iter().filter(|one| one.message_id != pinned);
        let other = others.next().unwrap().message_id.clone();
        state.set_pinned(CHAT, &other, true, cx)
    });
}

#[gpui_kit::test]
fn the_keyboard_stays_in_the_banner_while_a_message_is_pinned(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = open_chat(cx);
    pin_another_message(&mut visual, &app);
    tab_to_name(&mut visual, "Next pinned message");
    press_key(&mut visual, "enter");
    assert_eq!(focused_name(&mut visual), "Next pinned message");
    tab_to_name(&mut visual, UNPIN);
    press_key(&mut visual, "enter");
    node(&mut visual, "Group", "Pinned, ");
    assert_eq!(focused_name(&mut visual), UNPIN);
}

pub(super) fn popped_out(cx: &mut TestAppContext) -> (VisualTestContext, Entity<AppState>) {
    popped_out_chat(cx, CHAT)
}

/// A chat in a window of its own.
pub(super) fn popped_out_chat(
    cx: &mut TestAppContext,
    chat: &str,
) -> (VisualTestContext, Entity<AppState>) {
    let (mut main, app) = open_chat(cx);
    // The news of a meeting has a window too.
    let before = main.update(|_, cx| cx.windows());
    main.update(|_, cx| {
        let target = PopOutTarget {
            conversation_id: chat.to_owned(),
            thread_root: None,
        };
        pop_out(&app, &target, cx);
    });
    let mut windows = main.update(|_, cx| cx.windows()).into_iter();
    let window = windows.find(|window| !before.contains(window)).unwrap();
    let mut visual = VisualTestContext::from_window(window, &main);
    visual.update(|window, _| window.activate_a11y_for_test());
    bring_to_front(&mut visual);
    (visual, app)
}

fn unpin_for_somebody_else(visual: &mut VisualTestContext, app: &Entity<AppState>) {
    change(visual, app, |state, cx| {
        let pinned = state.pinned_messages(CHAT)[0].message_id.clone();
        state.set_pinned(CHAT, &pinned, false, cx)
    });
}

/// Nothing else in the window of a chat takes the keyboard. The user can be in another window.
#[gpui_kit::test]
fn the_window_of_a_chat_keeps_the_keyboard_when_the_banner_goes(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    for (stop, is_in_front) in [
        ("Pinned, ", true),
        ("Pinned, ", false),
        (UNPIN, true),
        (UNPIN, false),
    ] {
        let (mut visual, app) = popped_out(cx);
        while !focused_name(&mut visual).starts_with(stop) {
            visual.simulate_keystrokes("tab");
        }
        if !is_in_front {
            visual.deactivate_window();
        }
        unpin_for_somebody_else(&mut visual, &app);
        visual.simulate_keystrokes("up");
        assert_eq!(
            focused_name(&mut visual),
            "Messages",
            "{stop} {is_in_front}"
        );
    }
}

#[gpui_kit::test]
fn a_screen_reader_unpins_without_moving_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = open_chat(cx);
    tab_to_name(&mut visual, "Type a message");
    press(&mut visual, UNPIN, AccessibleAction::Click);
    assert!(nodes(&mut visual, "Group", "Pinned, ").is_empty());
    assert_eq!(focused_name(&mut visual), "Type a message");
}
