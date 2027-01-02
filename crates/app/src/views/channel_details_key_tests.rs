//! The keyboard and the screen reader in the details pane of a channel or chat.

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AccessibleAction, Bounds, Entity, Pixels, TestAppContext, VisualTestContext};
use gpui_kit::{Modifiers, px, size};
use serde_json::Value;

use super::calls_page_key_tests::{focused_name, press_key, tab_to_name};
use super::chat_list_speech_tests::{change, node, nodes, press, row_with_the_keyboard};
use super::message_speech_tests::opened;
use crate::app_state::{AppState, Selection};
use crate::i18n::locale_test_lock;
use crate::views::conversation::CHANNEL_DETAILS_TAG;

const CHANNEL: &str = "demo-channel-1-1";
/// Its threads open beside the posts.
const THREADS_CHANNEL: &str = "demo-channel-1-2";
const CHAT: &str = "demo-chat-release";
const CURSOR_TAG: &str = "shell/islands/main/channel-details/cursor";
const PEOPLE: &str = "People (";
const PINNED: &str = "Pinned";
const UPDATES: &str = "Updates";

type Window = (VisualTestContext, Entity<AppState>);

/// The pane, opened with the keyboard in a window of this height.
fn details_of(cx: &mut TestAppContext, selection: Selection, height: f32) -> Window {
    let (mut visual, app) = opened(cx, selection, 1280.);
    visual.simulate_resize(size(px(1280.), px(height)));
    open_details(&mut visual);
    (visual, app)
}

fn open_details(visual: &mut VisualTestContext) {
    let kinds = ["Open channel details", "Open chat details"];
    while !kinds.contains(&focused_name(visual).as_str()) {
        visual.simulate_keystrokes("tab");
    }
    press_key(visual, "enter");
}

fn row(visual: &mut VisualTestContext) -> String {
    row_with_the_keyboard(visual).1
}

/// The row with the ring, or else the control with the keyboard.
fn place_of_keyboard(visual: &mut VisualTestContext) -> Bounds<Pixels> {
    visual.run_until_parked();
    visual.update(|window, cx| window.render_frame(cx));
    let row = visual.debug_bounds(CURSOR_TAG);
    row.or_else(|| visual.update(|window, _| window.focused_bounds()))
        .expect("the keyboard is somewhere")
}

fn add_members(visual: &mut VisualTestContext, app: &Entity<AppState>, count: usize) {
    change(visual, app, |state, cx| {
        let chats = &mut state.sidebar.chats;
        let chat = chats.iter_mut().find(|chat| chat.id == CHAT).unwrap();
        let members = (0..count).map(|index| store::MemberRecord {
            user_id: Some(format!("8:orgid:zoe-{index}")),
            display_name: format!("Zoe {index}"),
        });
        chat.members.extend(members);
        cx.notify();
    });
}

/// The first posts of the channel become pinned.
fn pin_posts(visual: &mut VisualTestContext, app: &Entity<AppState>, channel: &str, count: usize) {
    change(visual, app, |state, cx| {
        let posts = state.store.messages(channel, None, 40).unwrap();
        let posts = posts.into_iter().filter(|post| post.reply_to_id.is_none());
        let pin = state.pins[CHANNEL][0].clone();
        let pins = posts.take(count).map(|post| {
            let mut pin = pin.clone();
            pin.message_id = post.message_id;
            pin
        });
        state.pins.insert(channel.into(), pins.collect());
        cx.notify();
    });
}

fn rename_channel(visual: &mut VisualTestContext, app: &Entity<AppState>, times: usize) {
    change(visual, app, |state, cx| {
        let posts = state.store.messages(CHANNEL, None, 1).unwrap();
        let renamed = (0..times).map(|index| store::MessageRecord {
            message_id: format!("renamed-{index}"),
            created_at: posts[0].created_at - chrono::Duration::minutes(index as i64),
            call_event_json: Some(format!(
                r#"{{"roster":{{"change":"Renamed","initiator_id":null,"initiator_name":"Ada","member_ids":[],"member_names":[],"topic":"Plan {index}"}}}}"#
            )),
            ..posts[0].clone()
        });
        state
            .store
            .upsert_messages(&renamed.collect::<Vec<_>>())
            .unwrap();
        cx.notify();
    });
}

#[gpui_kit::test]
fn every_stop_of_the_pane_scrolls_into_view(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = details_of(cx, Selection::Channel(CHANNEL.into()), 420.);
    rename_channel(&mut visual, &app, 5);
    tab_to_name(&mut visual, "Add people");
    let mut stops = Vec::new();
    for key in ["tab", "shift-tab"] {
        let last = if key == "tab" {
            "See all shared files"
        } else {
            "Add people"
        };
        while focused_name(&mut visual) != last {
            visual.simulate_keystrokes(key);
            let pane = visual.debug_bounds(CHANNEL_DETAILS_TAG).unwrap();
            let place = place_of_keyboard(&mut visual);
            let name = focused_name(&mut visual);
            assert!(
                place.top() >= pane.top() + px(48.),
                "{name}: {place:?} in {pane:?}"
            );
            assert!(
                place.bottom() <= pane.bottom(),
                "{name}: {place:?} in {pane:?}"
            );
            stops.push(name);
            assert!(stops.len() < 60, "{stops:?}");
        }
    }
    let faces = stops
        .iter()
        .filter(|name| name.starts_with("View profile, "));
    assert_eq!(faces.count(), 12, "{stops:?}");
    for list in [PINNED, UPDATES, "Shared"] {
        assert!(stops.contains(&list.to_owned()), "{stops:?}");
    }
}

#[gpui_kit::test]
fn all_people_of_a_channel_get_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = details_of(cx, Selection::Channel(CHANNEL.into()), 800.);
    tab_to_name(&mut visual, "See all people");
    press_key(&mut visual, "enter");
    assert!(focused_name(&mut visual).starts_with(PEOPLE));
    assert_eq!(row(&mut visual), "Dana Demo, You");
    press_key(&mut visual, "enter");
    visual.simulate_keystrokes("down");
    assert!(row(&mut visual).starts_with("Jonas Ortega, "));
    press_key(&mut visual, "enter");
    let chat = app.read_with(&visual, |state, _| state.selection.clone());
    assert!(matches!(chat, Some(Selection::Chat(_))), "{chat:?}");
}

#[gpui_kit::test]
fn the_rest_of_a_list_gets_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = details_of(cx, Selection::Chat(CHAT.into()), 500.);
    add_members(&mut visual, &app, 9);
    tab_to_name(&mut visual, "See everyone in this chat");
    press_key(&mut visual, "enter");
    assert!(row(&mut visual).starts_with("Zoe 1"), "the eighth of 15");
    visual.simulate_keystrokes("pagedown");
    let page = row(&mut visual);
    assert!(("Zoe 2".."Zoe 9").contains(&page.as_str()), "{page}");
    visual.simulate_keystrokes("end");
    assert!(row(&mut visual).starts_with("Zoe 8"));
    let pane = visual.debug_bounds(CHANNEL_DETAILS_TAG).unwrap();
    assert!(place_of_keyboard(&mut visual).bottom() <= pane.bottom());

    let (mut visual, app) = details_of(cx, Selection::Channel(CHANNEL.into()), 500.);
    rename_channel(&mut visual, &app, 5);
    tab_to_name(&mut visual, "See all, Updates");
    press_key(&mut visual, "enter");
    assert_eq!(focused_name(&mut visual), UPDATES);
    assert!(row(&mut visual).contains("Plan 3"), "the fourth");
    press_key(&mut visual, "enter");
    visual.simulate_keystrokes("home");
    assert!(row(&mut visual).contains("Plan 0"));
}

#[gpui_kit::test]
fn all_pinned_posts_open_and_close_with_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = details_of(cx, Selection::Channel(CHANNEL.into()), 800.);
    pin_posts(&mut visual, &app, CHANNEL, 6);
    tab_to_name(&mut visual, "See all pinned posts");
    press_key(&mut visual, "enter");
    assert_eq!(nodes(&mut visual, "Heading", PINNED).len(), 1);
    assert_eq!(focused_name(&mut visual), PINNED);
    let fourth = row(&mut visual);
    visual.simulate_keystrokes("up up up up up");
    assert_ne!(row(&mut visual), fourth);
    tab_to_name(&mut visual, "Back");
    press_key(&mut visual, "enter");
    assert_eq!(focused_name(&mut visual), PINNED);
    node(&mut visual, "Heading", PEOPLE);
}

#[gpui_kit::test]
fn a_screen_reader_finds_what_the_pane_shows(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = details_of(cx, Selection::Chat(CHAT.into()), 800.);
    for heading in ["In this chat", "People (5), Agents (1)", PINNED, "Shared"] {
        node(&mut visual, "Heading", heading);
    }
    node(&mut visual, "ListItem", "Dana Demo, You");
    add_members(&mut visual, &app, 1);
    change(&mut visual, &app, |state, _| {
        let zoe = state.profiles.entry("8:orgid:zoe-0".to_owned());
        zoe.or_default().fetching = true;
    });
    press(&mut visual, "View profile, Zoe 0", AccessibleAction::Click);
    let card = visual.debug_bounds("profile-card").expect("a profile card");
    assert!(card.right() > px(954.), "beside the face: {card:?}");
    press_key(&mut visual, "escape");
    let status = nodes(&mut visual, "Button", "Jonas Ortega, ");
    let row = status[0]["label"].as_str().unwrap().to_owned();
    press(&mut visual, &row, AccessibleAction::Click);
    let chat = app.read_with(&visual, |state, _| state.selection.clone());
    assert_ne!(chat, Some(Selection::Chat(CHAT.into())));
}

#[gpui_kit::test]
fn enter_on_a_pinned_post_gives_its_thread_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let boxes = [
        (CHANNEL, "Type a message"),
        (THREADS_CHANNEL, "Reply in thread"),
    ];
    for (channel, message_box) in boxes {
        let (mut visual, app) = opened(cx, Selection::Channel(channel.into()), 1280.);
        pin_posts(&mut visual, &app, channel, 2);
        open_details(&mut visual);
        tab_to_name(&mut visual, PINNED);
        press_key(&mut visual, "enter");
        assert_eq!(focused_name(&mut visual), message_box, "{channel}");
    }
}

#[gpui_kit::test]
fn a_press_on_a_pinned_post_gives_its_thread_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = details_of(cx, Selection::Channel(CHANNEL.into()), 800.);
    tab_to_name(&mut visual, PINNED);
    let post = row(&mut visual);
    press(&mut visual, &post, AccessibleAction::Click);
    assert_eq!(focused_name(&mut visual), "Type a message");
}

#[gpui_kit::test]
fn the_page_gets_the_keyboard_when_the_pane_closes(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = details_of(cx, Selection::Channel(CHANNEL.into()), 800.);
    tab_to_name(&mut visual, "Add people");
    visual.simulate_keystrokes("shift-tab");
    assert_eq!(focused_name(&mut visual), "Close channel details");
    press_key(&mut visual, "enter");
    assert!(visual.debug_bounds(CHANNEL_DETAILS_TAG).is_none());
    visual.simulate_keystrokes("down");
    assert_eq!(focused_name(&mut visual), "Messages");
}

#[gpui_kit::test]
fn a_click_leaves_the_keyboard_in_the_message_box(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = details_of(cx, Selection::Chat(CHAT.into()), 800.);
    add_members(&mut visual, &app, 9);
    tab_to_name(&mut visual, "Type a message");
    let see_all = visual.debug_bounds("channel-details-see-all-people");
    visual.simulate_click(see_all.unwrap().center(), Modifiers::default());
    node(&mut visual, "Button", "Zoe 8");
    assert_eq!(focused_name(&mut visual), "Type a message");
}

#[gpui_kit::test]
fn the_arrow_keys_pass_two_files_with_one_name(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = opened(cx, Selection::Chat(CHAT.into()), 1280.);
    change(&mut visual, &app, |state, _| {
        let id = "m2c".to_owned();
        let found = state.store.messages_by_id(CHAT, std::slice::from_ref(&id));
        let mut message = found.unwrap().remove(&id).unwrap();
        let mut files: Vec<Value> = serde_json::from_str(&message.attachments_json).unwrap();
        files.insert(0, files[0].clone());
        message.attachments_json = serde_json::to_string(&files).unwrap();
        state.store.upsert_messages(&[message]).unwrap();
    });
    open_details(&mut visual);
    tab_to_name(&mut visual, "Shared");
    let mut files = vec![row(&mut visual)];
    for _ in 0..2 {
        visual.simulate_keystrokes("down");
        files.push(row(&mut visual));
    }
    assert_eq!(files[1], files[0]);
    assert!(files[2].starts_with("Rollout-Plan.pdf"), "{files:?}");
}
