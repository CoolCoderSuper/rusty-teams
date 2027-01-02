//! The lists of the details pane. Each is one stop of the Tab key, the arrow keys go through its
//! rows.

use std::rc::Rc;

use app_ui_kit::key_stops::StopScroll;
use app_ui_kit::list_cursor::{ListCursor, ListKey, ListMarks, with_mouse_press};
use app_ui_kit::spoken::SpokenControl as _;
use gpui_kit::component::v_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::ConversationView;
use crate::theme;
use crate::views::shortcuts::{
    ScrollMessagesPageDown, ScrollMessagesPageUp, ScrollMessagesToBottom, ScrollMessagesToTop,
};

const CURSOR_TAG: &str = "shell/islands/main/channel-details/cursor";
/// Of a row with two lines.
const ROW_HEIGHT: f32 = 50.;

#[derive(Clone, Copy)]
pub(super) enum DetailsList {
    People,
    Pinned,
    Updates,
    Files,
}

impl DetailsList {
    const COUNT: usize = 4;

    fn id(self) -> &'static str {
        match self {
            DetailsList::People => "channel-details-people",
            DetailsList::Pinned => "channel-details-pinned",
            DetailsList::Updates => "channel-details-updates",
            DetailsList::Files => "channel-details-files",
        }
    }
}

/// What a row of the pane opens.
#[derive(Clone)]
pub(super) enum DetailsPress {
    Chat {
        user_id: String,
    },
    Message {
        conversation_id: String,
        message_id: String,
    },
    File {
        conversation_id: String,
        message_id: String,
        /// Of the files that the row is one of.
        generation: u64,
    },
}

impl DetailsPress {
    fn message_id(&self) -> Option<&str> {
        match self {
            DetailsPress::Chat { .. } => None,
            DetailsPress::Message { message_id, .. } | DetailsPress::File { message_id, .. } => {
                Some(message_id)
            }
        }
    }
}

/// The rows of one list, in order. Some only say something.
pub(super) type DetailsRows = Vec<(SharedString, Option<DetailsPress>)>;

pub(super) struct DetailsLists {
    pub(super) scroll: StopScroll,
    cursors: [ListCursor; DetailsList::COUNT],
}

impl DetailsLists {
    pub(super) fn new(cx: &App) -> Self {
        let cursors = std::array::from_fn(|_| ListCursor::new(CURSOR_TAG, cx));
        DetailsLists {
            scroll: StopScroll::default().leave_to(&cursors),
            cursors,
        }
    }

    pub(super) fn reset(&mut self) {
        for cursor in &mut self.cursors {
            cursor.reset();
        }
    }

    pub(super) fn has_focus(&self, window: &Window) -> bool {
        self.cursors.iter().any(|cursor| cursor.has_focus(window))
    }

    fn rows_in_view(&self) -> isize {
        let view = f32::from(self.scroll.handle.bounds().size.height);
        (view / ROW_HEIGHT).max(1.) as isize
    }

    fn cursor(&mut self, list: DetailsList) -> &mut ListCursor {
        &mut self.cursors[list as usize]
    }

    /// Call it once in each frame that draws the list.
    pub(super) fn marks(
        &mut self,
        list: DetailsList,
        rows: &DetailsRows,
        window: &Window,
    ) -> ListMarks {
        let scroll = self.scroll.handle.clone();
        let cursor = self.cursor(list);
        let has_to_scroll = cursor.follow_row(rows, window).is_some();
        let marks = cursor.marks(rows, window);
        match has_to_scroll {
            true => marks.reveal_in(&scroll),
            false => marks,
        }
    }
}

impl ConversationView {
    /// The drawn rows as a list that the arrow keys go through.
    pub(super) fn details_list(
        &self,
        list: DetailsList,
        name: String,
        rows: DetailsRows,
        marks: &ListMarks,
        drawn: Vec<AnyElement>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let has_rows = !rows.is_empty();
        let marked = drawn.into_iter().zip(&rows);
        let marked: Vec<AnyElement> = marked
            .map(|(drawn, (row, _))| {
                let pressed = row.clone();
                let marked = marks.mark(row, drawn).into_any_element();
                with_mouse_press(
                    marked,
                    cx.listener(move |this, _, _, _| {
                        this.details_lists.cursor(list).go_to(pressed.clone())
                    }),
                )
            })
            .collect();
        let held = marks.hold(v_flex(), (list.id(), name), has_rows);
        let rows = Rc::new(rows);
        let keyed = rows.clone();
        self.with_scroll_keys(held, list, rows, cx)
            .on_key_down(cx.listener(move |this, event, window, cx| {
                this.on_details_key(list, &keyed, event, window, cx)
            }))
            .w_full()
            .gap(px(4.))
            .children(marked)
    }

    /// Home, End and the page keys are shortcuts that scroll the messages. In a list they go
    /// through its rows.
    fn with_scroll_keys(
        &self,
        held: Stateful<Div>,
        list: DetailsList,
        rows: Rc<DetailsRows>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let move_by = move |by: isize| {
            let rows = rows.clone();
            move |this: &mut Self, cx: &mut Context<Self>| {
                this.details_lists.cursor(list).move_by(&rows, by);
                cx.notify();
            }
        };
        let (to_top, to_bottom) = (move_by(isize::MIN), move_by(isize::MAX));
        let page = self.details_lists.rows_in_view();
        let (page_up, page_down) = (move_by(-page), move_by(page));
        held.on_action(cx.listener(move |this, _: &ScrollMessagesToTop, _, cx| to_top(this, cx)))
            .on_action(
                cx.listener(move |this, _: &ScrollMessagesToBottom, _, cx| to_bottom(this, cx)),
            )
            .on_action(cx.listener(move |this, _: &ScrollMessagesPageUp, _, cx| page_up(this, cx)))
            .on_action(
                cx.listener(move |this, _: &ScrollMessagesPageDown, _, cx| page_down(this, cx)),
            )
    }

    fn on_details_key(
        &mut self,
        list: DetailsList,
        rows: &DetailsRows,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.details_lists.cursor(list).key(event, rows, window) else {
            return;
        };
        cx.stop_propagation();
        cx.notify();
        if let ListKey::Press(pressed) = key
            && let Some((_, Some(press))) = rows.iter().find(|(row, _)| *row == pressed)
        {
            self.press_in_details(press, window, cx);
        }
    }

    pub(super) fn press_in_details(
        &mut self,
        press: &DetailsPress,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self.details_lists.has_focus(window) {
            // Its thread takes the place of the pane and gets the keyboard.
            self.opened_by_user = press.message_id().map(str::to_owned);
        }
        match press {
            DetailsPress::Chat { user_id } => {
                self.app
                    .update(cx, |state, cx| state.open_chat_with(user_id, cx));
            }
            DetailsPress::Message {
                conversation_id,
                message_id,
            } => self.jump_to_message(conversation_id, message_id, cx),
            DetailsPress::File {
                conversation_id,
                message_id,
                generation,
            } => {
                if self.shows_files_of(conversation_id, *generation, cx) {
                    self.jump_to_message(conversation_id, message_id, cx);
                }
            }
        }
    }

    fn shows_files_of(&self, conversation_id: &str, generation: u64, cx: &App) -> bool {
        self.channel_details_open
            && self.initial_message_cache_current(cx)
            && self.initial_shared_generation() == generation
            && self.details_conversation_id().as_deref() == Some(conversation_id)
    }

    /// A row that opens something, for the mouse and for the press of a screen reader.
    pub(super) fn details_row_press(
        &self,
        row: Stateful<Div>,
        press: Option<DetailsPress>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        row.when_some(press, |row, press| {
            row.cursor_pointer()
                .hover(|row| row.bg(theme::row_hover()))
                .on_press(
                    cx.listener(move |this, _, window, cx| {
                        this.press_in_details(&press, window, cx)
                    }),
                )
        })
    }

    /// A button that shows the rest of a list goes when it is pressed. After a key the keyboard
    /// goes on at the first row that it showed.
    pub(super) fn go_on_in_details(
        &mut self,
        list: DetailsList,
        row: Option<SharedString>,
        press: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if takes_keyboard_from(press, window) {
            let cursor = self.details_lists.cursor(list);
            if let Some(row) = row {
                cursor.go_to(row);
            }
            cursor.focus(window, cx);
        }
    }
}

/// Whether the control that was pressed had the keyboard. The press of a screen reader looks like a
/// click, and a click doesn't take the keyboard from a text field.
pub(super) fn takes_keyboard_from(press: &ClickEvent, window: &Window) -> bool {
    let is_typing = || {
        let contexts = window.context_stack();
        contexts.iter().any(|context| context.contains("Input"))
    };
    press.is_keyboard() || window.is_a11y_active() && !is_typing()
}
