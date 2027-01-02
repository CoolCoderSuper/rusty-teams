//! The keyboard at the message box: files, quoted messages, links and posts.

use std::time::Duration;

use gpui_kit::{
    AccessibleAction, ClipboardEntry, ClipboardItem, Entity, ExternalPaths, Modifiers,
    TestAppContext, VisualTestContext,
};

use super::calls_page_key_tests::{focused_name, press_key, tab_to_name};
use super::chat_list_menu_key_tests::{menu_of_key, pick};
use super::chat_list_speech_tests::{node, nodes, press, spoken_texts};
use super::chat_top_key_tests::{popped_out, popped_out_chat};
use super::message_speech_tests::opened;
use super::rail_key_tests::hold_enter;
use crate::app_state::{AppEvent, AppState, Selection};
use crate::i18n::locale_test_lock;
use crate::settings_section::SettingsSection;
use crate::views::composer::REPLY_STRIPS_TAG;

const CHAT: &str = "demo-chat-release";
const MARA_CHAT: &str = "demo-chat-mara";
const BOX: &str = "Type a message";
const DOCUMENT: &str = "https://contoso.sharepoint.com/sites/plan/a.docx";
const MEETING: &str = "https://teams.microsoft.com/meet/1234567890?p=abcdef";
const MENU_KEY: &str = "menu";
const SUBJECT: &str = "Add a subject";
const FILE: &str = "Remove, plan.txt";
/// The demo sends nothing and says so.
const NOT_SENT: &str = "nothing was sent";

fn at_the_box(cx: &mut TestAppContext) -> (VisualTestContext, Entity<AppState>) {
    let (mut visual, app) = opened(cx, Selection::Chat(CHAT.into()), 1280.);
    tab_to_name(&mut visual, BOX);
    (visual, app)
}

fn paste_files(visual: &mut VisualTestContext, names: &[&str]) {
    let folder = tempfile::tempdir().unwrap();
    let paths = names.iter().map(|name| {
        let path = folder.path().join(name);
        std::fs::write(&path, "plan").unwrap();
        path
    });
    let files = ClipboardEntry::ExternalPaths(ExternalPaths(paths.collect()));
    visual.write_to_clipboard(ClipboardItem {
        entries: vec![files],
    });
    visual.simulate_keystrokes("ctrl-v");
    wait(visual, 5);
}

fn wait(visual: &mut VisualTestContext, seconds: u64) {
    visual.run_until_parked();
    visual
        .executor()
        .advance_clock(Duration::from_secs(seconds));
    visual.run_until_parked();
}

fn type_text(visual: &mut VisualTestContext, text: &str) {
    visual.simulate_input(text);
    wait(visual, 1);
}

/// Presses the control with a key. It goes, and the keyboard goes on in the text.
fn press_what_goes(visual: &mut VisualTestContext, name: &str) {
    tab_to_name(visual, name);
    press_key(visual, "enter");
    assert!(nodes(visual, "Button", name).is_empty(), "{name}");
    assert_eq!(focused_name(visual), BOX, "{name}");
}

#[gpui_kit::test]
fn a_file_is_sent_again_and_removed_with_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = at_the_box(cx);
    paste_files(&mut visual, &["plan.txt", "fail.txt"]);
    press_what_goes(&mut visual, "Retry, fail.txt");
    wait(&mut visual, 5);
    press_what_goes(&mut visual, FILE);
    press_what_goes(&mut visual, "Remove, fail.txt");
}

#[gpui_kit::test]
fn a_quoted_message_is_removed_with_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = at_the_box(cx);
    tab_to_name(&mut visual, "Messages");
    menu_of_key(&mut visual, MENU_KEY);
    pick(&mut visual, "Reply");
    assert_eq!(focused_name(&mut visual), BOX);
    let close = nodes(&mut visual, "Button", "Remove, ").remove(0);
    press_what_goes(&mut visual, close["label"].as_str().unwrap());
}

#[gpui_kit::test]
fn who_may_open_a_linked_file_is_chosen_with_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = at_the_box(cx);
    type_text(&mut visual, &format!("{DOCUMENT} {MEETING} "));
    tab_to_name(&mut visual, "Join");
    tab_to_name(&mut visual, "Manage access");
    press_key(&mut visual, "enter");
    visual.simulate_keystrokes("escape");
    assert_eq!(focused_name(&mut visual), "Manage access");
    press_key(&mut visual, "enter");
    visual.simulate_keystrokes("down");
    press_key(&mut visual, "enter");
    assert!(nodes(&mut visual, "Button", "Manage access").is_empty());
    assert_eq!(focused_name(&mut visual), BOX);
}

#[gpui_kit::test]
fn the_preview_of_a_link_is_reached_and_closed_with_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = at_the_box(cx);
    type_text(&mut visual, "https://example.com/plan ");
    let card = nodes(&mut visual, "Button", "Release checklist Q4").remove(0);
    tab_to_name(&mut visual, card["label"].as_str().unwrap());
    press_what_goes(&mut visual, "Close");
}

fn says_not_sent(visual: &mut VisualTestContext) -> bool {
    let notices = spoken_texts(visual);
    notices.iter().any(|text| text.contains(NOT_SENT))
}

fn written(visual: &mut VisualTestContext) -> String {
    let text = node(visual, "MultilineTextInput", BOX);
    text["value"].as_str().unwrap_or_default().to_owned()
}

#[gpui_kit::test]
fn an_edit_is_given_up_with_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = at_the_box(cx);
    press_key(&mut visual, "up");
    assert_ne!(written(&mut visual), "");
    press_what_goes(&mut visual, "Cancel");
    assert_eq!(written(&mut visual), "");
}

#[gpui_kit::test]
fn an_urgent_message_becomes_a_standard_one_with_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = at_the_box(cx);
    for entry in ["Actions and apps", "Set delivery options", "Urgent"] {
        press(&mut visual, entry, AccessibleAction::Click);
    }
    press_what_goes(&mut visual, "Send as standard");
}

fn press_post_button(visual: &mut VisualTestContext, name: &str) {
    tab_to_name(visual, name);
    press_key(visual, "enter");
}

#[gpui_kit::test]
fn a_post_is_started_and_closed_with_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let channel = Selection::Channel("demo-channel-1-1".into());
    let (mut visual, _) = opened(cx, channel, 1280.);
    for start in ["Post in channel", "Announcement"] {
        press_post_button(&mut visual, start);
        assert!(nodes(&mut visual, "Button", start).is_empty() || start == "Announcement");
        press_post_button(&mut visual, "Close");
        // The keyboard is on the page, and goes on from there.
        press_post_button(&mut visual, "Post in channel");
        press_post_button(&mut visual, "Close");
    }
}

#[gpui_kit::test]
fn the_banner_of_an_announcement_gets_its_colour_with_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let channel = Selection::Channel("demo-channel-1-1".into());
    let (mut visual, _) = opened(cx, channel, 1280.);
    press_post_button(&mut visual, "Announcement");
    let is_chosen = |visual: &mut VisualTestContext, name: &str| {
        node(visual, "Button", name)["toggled"].as_str() == Some("True")
    };
    for colour in ["Indigo", "Rose"] {
        press_post_button(&mut visual, colour);
        assert!(is_chosen(&mut visual, colour), "{colour}");
        assert_eq!(focused_name(&mut visual), colour);
    }
}

fn suggest_answers(visual: &mut VisualTestContext, app: &Entity<AppState>) {
    app.update(visual, |state, cx| {
        let newest = state.store.messages(CHAT, None, 1).unwrap().remove(0);
        let answers = crate::demo::suggested_answers(&newest.message_id);
        state.keep_suggested_replies(CHAT, answers, cx);
    });
}

/// They can't be seen while the messages are scrolled up. Nothing else in the window of a chat
/// takes the keyboard then.
#[gpui_kit::test]
fn the_keyboard_goes_on_when_the_suggested_answers_go(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = popped_out(cx);
    suggest_answers(&mut visual, &app);
    tab_to_name(&mut visual, "Thanks!");
    visual.simulate_keystrokes("pageup");
    visual.run_until_parked();
    visual.simulate_keystrokes("up");
    assert_eq!(focused_name(&mut visual), "Messages");
}

#[gpui_kit::test]
fn a_suggested_answer_is_sent_with_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = opened(cx, Selection::Chat(CHAT.into()), 1280.);
    suggest_answers(&mut visual, &app);
    press_post_button(&mut visual, "Thanks!");
    assert!(says_not_sent(&mut visual));
    assert_eq!(focused_name(&mut visual), BOX);
}

fn partner_is_away(visual: &mut VisualTestContext, app: &Entity<AppState>) {
    app.update(visual, |state, cx| {
        let mut chats = state.sidebar.chats.iter_mut();
        let chat = chats.find(|chat| chat.id == MARA_CHAT).unwrap();
        for member in &mut chat.members {
            if member.user_id.as_deref() == Some(crate::demo::MARA_ID) {
                member.user_id = Some(crate::demo::LEA_ID.to_owned());
            }
        }
        cx.notify();
    });
}

#[gpui_kit::test]
fn the_absence_notice_is_closed_with_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = opened(cx, Selection::Chat(MARA_CHAT.into()), 1280.);
    partner_is_away(&mut visual, &app);
    press_what_goes(&mut visual, "Close");
}

/// The status of the partner can change while the keyboard is at the notice.
#[gpui_kit::test]
fn the_window_of_a_chat_keeps_the_keyboard_when_the_absence_ends(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = popped_out_chat(cx, MARA_CHAT);
    partner_is_away(&mut visual, &app);
    tab_to_name(&mut visual, "Close");
    app.update(&mut visual, |state, cx| {
        state.dismiss_absence_notice(MARA_CHAT, cx)
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("up");
    assert_eq!(focused_name(&mut visual), "Messages");
}

fn quote_messages(visual: &mut VisualTestContext, count: usize) {
    for _ in 0..count {
        tab_to_name(visual, "Messages");
        visual.simulate_keystrokes("up");
        menu_of_key(visual, MENU_KEY);
        pick(visual, "Reply");
    }
    assert_eq!(nodes(visual, "Button", "Remove, ").len(), count);
}

#[gpui_kit::test]
fn many_quoted_messages_scroll_to_the_one_with_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = at_the_box(cx);
    quote_messages(&mut visual, 5);
    for _ in 0..5 {
        visual.simulate_keystrokes("shift-tab");
        assert!(focused_name(&mut visual).starts_with("Remove, "));
        wait(&mut visual, 0);
        let strips = visual.debug_bounds(REPLY_STRIPS_TAG).unwrap();
        let button = visual.update(|window, _| window.focused_bounds()).unwrap();
        let is_in_view = button.top() >= strips.top() && button.bottom() <= strips.bottom();
        assert!(is_in_view, "{button:?} in {strips:?}");
    }
}

/// A click leaves the keyboard where it is, unless what had it goes.
#[gpui_kit::test]
fn a_click_takes_the_keyboard_from_nothing_else(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = at_the_box(cx);
    for (before, after) in [("Messages", "Messages"), (FILE, BOX)] {
        tab_to_name(&mut visual, BOX);
        paste_files(&mut visual, &["plan.txt"]);
        tab_to_name(&mut visual, FILE);
        let button = visual.update(|window, _| window.focused_bounds()).unwrap();
        tab_to_name(&mut visual, before);
        visual.simulate_click(button.center(), Modifiers::default());
        assert!(nodes(&mut visual, "Button", FILE).is_empty());
        assert_eq!(focused_name(&mut visual), after, "{before}");
    }
}

/// A screen reader presses a button while the keyboard is at another place.
#[gpui_kit::test]
fn a_screen_reader_press_leaves_the_keyboard_elsewhere(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let channel = Selection::Channel("demo-channel-1-1".into());
    let (mut visual, _) = opened(cx, channel, 1280.);
    press_post_button(&mut visual, "Post in channel");
    for place in [SUBJECT, "Close"] {
        tab_to_name(&mut visual, BOX);
        paste_files(&mut visual, &["plan.txt"]);
        tab_to_name(&mut visual, place);
        press(&mut visual, FILE, AccessibleAction::Click);
        assert!(nodes(&mut visual, "Button", FILE).is_empty());
        assert_eq!(focused_name(&mut visual), place);
    }
}

#[gpui_kit::test]
fn the_hint_about_enter_opens_the_settings_with_the_keyboard(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, app) = at_the_box(cx);
    let mut events = visual.events(&app);
    type_text(&mut visual, "Ready");
    let buttons = nodes(&mut visual, "Button", "").into_iter();
    let mut names = buttons.filter_map(|button| button["label"].as_str().map(str::to_owned));
    let hint = names.find(|name| name.contains("starts a new line"));
    tab_to_name(&mut visual, &hint.expect("the hint"));
    press_key(&mut visual, "enter");
    let opened = std::iter::from_fn(|| events.try_recv().ok());
    let is_settings = |event| matches!(event, AppEvent::Settings(SettingsSection::Chats));
    assert!(opened.into_iter().any(is_settings));
}

/// The Enter that closed the menu of a message is still down.
#[gpui_kit::test]
fn a_held_enter_removes_nothing(cx: &mut TestAppContext) {
    let _english = locale_test_lock();
    let (mut visual, _) = at_the_box(cx);
    paste_files(&mut visual, &["plan.txt"]);
    tab_to_name(&mut visual, FILE);
    hold_enter(&mut visual);
    assert_eq!(nodes(&mut visual, "Button", FILE).len(), 1);
}
