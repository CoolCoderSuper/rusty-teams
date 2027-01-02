//! The groups and calendars of the list beside the calendar. The arrow keys go through all of them,
//! as one stop of the Tab key.

use std::collections::HashSet;
use std::rc::Rc;

use app_ui_kit::key_stops::StopScroll;
use app_ui_kit::list_cursor::{ListCursor, ListKey, ListMarks, with_mouse_press};
use app_ui_kit::shown_when_reached::shown_when_reached;
use app_ui_kit::spoken::{SpokenControl as _, joined, open_words};
use gpui_kit::assets::IconName;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::calendar_view::CalendarView;
use crate::CalendarState;
use crate::call::calendar_list::GroupCheck;
use crate::i18n::tr;
use crate::theme;
use crate::views::widgets::icon;

pub const PICKER_CURSOR_TAG: &str = "shell/islands/calendar/picker/cursor";
const ROW_HEIGHT: f32 = 28.;
const CHECK_SIZE: f32 = 14.;
/// The boxes start at the edge of their row, so the ring lies outside it.
const RING_OUTSET: f32 = 4.;

type Act = Rc<dyn Fn(&mut App)>;
type BuildMenu = Rc<dyn Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu>;

/// What the list draws from top to bottom.
pub(super) enum PickerPart {
    Group(PickerGroup),
    Row(PickerRow),
    Notice(AnyElement),
}

/// A header with the calendars below it, none while it is folded.
pub(super) struct PickerGroup {
    pub id: String,
    pub title: String,
    pub check: GroupCheck,
    pub toggle: Act,
    pub fold: GroupFold,
    pub menu: Option<RowMenu>,
    pub tag: Option<&'static str>,
    pub rows: Vec<PickerRow>,
}

pub(super) struct PickerRow {
    pub id: String,
    pub press: Act,
    pub face: RowFace,
}

pub(super) enum RowFace {
    Calendar(CalendarFace),
    /// "Show all" or "Show fewer" below a long group.
    ShowAll(String),
}

pub(super) struct CalendarFace {
    pub label: String,
    /// What the row draws after the label, as that it is loading.
    pub note: Option<String>,
    pub badge: Option<AnyElement>,
    pub on: bool,
    pub color: Hsla,
    pub menu: Option<RowMenu>,
}

/// What the "..." of a row opens, and a right click on it.
#[derive(Clone)]
pub(super) struct RowMenu {
    build: BuildMenu,
    tag: Option<&'static str>,
}

impl RowMenu {
    pub fn new(
        build: impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
    ) -> Self {
        RowMenu {
            build: Rc::new(build),
            tag: None,
        }
    }

    pub fn tagged(self, tag: &'static str) -> Self {
        RowMenu {
            tag: Some(tag),
            ..self
        }
    }

    /// The "..." of a row, shown while the pointer is over `hover` or the keyboard is on it.
    fn button(self, id: &str, name: &str, hover: SharedString, is_stop: bool) -> Div {
        let (build, tag) = (self.build, self.tag);
        let button = Button::new(SharedString::from(format!("{id}-menu")))
            .small()
            .ghost()
            .icon(IconName::Ellipsis)
            .tab_stop(is_stop)
            .accessibility_label(joined([tr("card.more_actions"), name.to_owned()]))
            .dropdown_menu(move |menu, window, cx| build(menu, window, cx));
        let area = SharedString::from(format!("{id}-menu-area"));
        div()
            .when_some(tag, |area, tag| area.debug_selector(move || tag.into()))
            .flex_none()
            // The row's own click would toggle the calendar.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(shown_when_reached(area, hover, button))
    }
}

/// Folds the calendars under a group header.
#[derive(Clone)]
pub(super) struct GroupFold {
    calendar: Entity<CalendarState>,
    group: String,
    /// As it is drawn.
    pub collapsed: bool,
}

impl GroupFold {
    pub fn new(calendar: &Entity<CalendarState>, group: &str, collapsed: bool) -> Self {
        GroupFold {
            calendar: calendar.clone(),
            group: group.to_owned(),
            collapsed,
        }
    }

    fn is_open(&self, cx: &App) -> bool {
        let prefs = &self.calendar.read(cx).calendar_prefs;
        !prefs.group_collapsed(&self.group)
    }

    fn set(&self, open: bool, cx: &mut App) {
        if self.is_open(cx) != open {
            self.toggle(cx);
        }
    }

    fn toggle(&self, cx: &mut App) {
        self.calendar.update(cx, |state, cx| {
            state.update_calendar_prefs(|prefs| prefs.toggle_group(&self.group), cx)
        })
    }
}

/// What the keys do on a header or a calendar.
struct RowKeys {
    press: Act,
    /// For a header.
    fold: Option<GroupFold>,
    /// For a calendar in a group.
    header: Option<SharedString>,
}

type KeyedRows = Vec<(SharedString, RowKeys)>;

fn keyed_rows(parts: &[PickerPart]) -> KeyedRows {
    let of_row = |row: &PickerRow, header: Option<SharedString>| {
        let keys = RowKeys {
            press: row.press.clone(),
            fold: None,
            header,
        };
        (SharedString::from(row.id.clone()), keys)
    };
    let of_group = |group: &PickerGroup| -> KeyedRows {
        let header = SharedString::from(group.id.clone());
        let keys = RowKeys {
            press: group.toggle.clone(),
            fold: Some(group.fold.clone()),
            header: None,
        };
        let below = group
            .rows
            .iter()
            .map(|row| of_row(row, Some(header.clone())));
        std::iter::once((header.clone(), keys))
            .chain(below)
            .collect()
    };
    let rows = parts.iter().flat_map(|part| match part {
        PickerPart::Group(group) => of_group(group),
        PickerPart::Row(row) => vec![of_row(row, None)],
        PickerPart::Notice(_) => Vec::new(),
    });
    rows.collect()
}

/// The ids of rows that stay although a shortened list would hide them.
pub(super) type KeptRows = HashSet<SharedString>;

/// The place of the keyboard in the list, and how far the pane is scrolled.
pub(super) struct PickerKeys {
    cursor: ListCursor,
    pub scroll: StopScroll,
    kept: KeptRows,
    /// The last row that the keys worked on. Its "..." has the keyboard when the list has not.
    keyed: Option<SharedString>,
}

impl PickerKeys {
    pub fn new(cx: &App) -> Self {
        let cursor = ListCursor::new(PICKER_CURSOR_TAG, cx);
        PickerKeys {
            scroll: StopScroll::default().leave_to(std::slice::from_ref(&cursor)),
            cursor,
            kept: KeptRows::new(),
            keyed: None,
        }
    }

    /// Every row that had the keyboard since it came to the list.
    pub fn rows_to_keep(&mut self, window: &Window, cx: &App) -> &KeptRows {
        if !self.cursor.contains_focus(window, cx) {
            self.kept.clear();
        }
        if let Some(row) = self.cursor.row_with_the_keys(window) {
            self.kept.insert(row.clone());
            self.keyed = Some(row.clone());
        }
        &self.kept
    }

    /// The "..." of a row had the keyboard, and it went with the row: the list takes it.
    fn follow_removed_row(&mut self, rows: &KeyedRows, window: &mut Window, cx: &mut App) {
        let is_gone = |of: &SharedString| !rows.iter().any(|(row, _)| row == of);
        let keyed_is_gone = self.keyed.take_if(|row| is_gone(row)).is_some();
        let chosen_is_gone = self.cursor.chosen_row().is_some_and(is_gone);
        if (keyed_is_gone || chosen_is_gone) && self.cursor.contains_focus(window, cx) {
            self.cursor.focus(window, cx);
        }
    }

    fn marks(&mut self, rows: &KeyedRows, window: &Window) -> ListMarks {
        let has_to_scroll = self.cursor.follow_row(rows, window).is_some();
        let marks = self.cursor.marks(rows, window).ring_outset(RING_OUTSET);
        match has_to_scroll {
            true => marks.reveal_in(&self.scroll.handle),
            false => marks,
        }
    }

    /// Whether the key was for the list.
    fn on_key(
        &mut self,
        rows: &KeyedRows,
        event: &KeyDownEvent,
        window: &Window,
        cx: &mut App,
    ) -> bool {
        if self.fold_by_key(rows, event, window, cx) {
            return true;
        }
        match self.cursor.key(event, rows, window) {
            Some(ListKey::Press(pressed)) => {
                if let Some((_, keys)) = rows.iter().find(|(row, _)| *row == pressed) {
                    (keys.press)(cx);
                }
                true
            }
            Some(ListKey::Taken) => true,
            None => false,
        }
    }

    /// The side keys open and close a group, as in a tree. From a calendar the closing key goes to
    /// its header.
    fn fold_by_key(
        &mut self,
        rows: &KeyedRows,
        event: &KeyDownEvent,
        window: &Window,
        cx: &mut App,
    ) -> bool {
        let opens = match event.keystroke.key.as_str() {
            "right" => !mirrored(),
            "left" => mirrored(),
            _ => return false,
        };
        let on = self.cursor.row_with_the_keys(window);
        let on = on.and_then(|on| rows.iter().find(|(row, _)| row == on));
        let Some((_, keys)) = on.filter(|_| !event.keystroke.modifiers.modified()) else {
            return false;
        };
        match (&keys.fold, &keys.header) {
            (Some(fold), _) => fold.set(opens, cx),
            (None, Some(header)) if !opens => {
                self.cursor.go_to(header.clone());
                self.cursor.move_by(rows, 0);
            }
            _ => {}
        }
        true
    }
}

/// The whole list, which scrolls with the rest of the pane.
pub(super) fn picker_list(
    parts: Vec<PickerPart>,
    keys: &mut PickerKeys,
    window: &mut Window,
    cx: &mut Context<CalendarView>,
) -> Stateful<Div> {
    let rows = keyed_rows(&parts);
    keys.follow_removed_row(&rows, window, cx);
    let marks = keys.marks(&rows, window);
    let drawn = parts.into_iter().map(|part| match part {
        PickerPart::Group(group) => draw_group(group, &marks, cx).into_any_element(),
        PickerPart::Row(row) => draw_row(row, &marks, cx),
        PickerPart::Notice(notice) => notice,
    });
    let list = v_flex().w_full().flex_none().gap(px(4.)).children(drawn);
    let name = tr("calendar.view.title");
    marks
        .hold(list, ("calendar-picker-list", name), !rows.is_empty())
        .on_key_down(cx.listener(move |view, event, window, cx| {
            if view.picker_keys.on_key(&rows, event, window, cx) {
                cx.stop_propagation();
                cx.notify();
            }
        }))
}

/// With the ring around it. The keys go on from the row that the mouse pressed.
fn marked(id: &str, row: AnyElement, marks: &ListMarks, cx: &Context<CalendarView>) -> AnyElement {
    let pressed = SharedString::from(id.to_owned());
    with_mouse_press(
        marks.mark(id, row).into_any_element(),
        cx.listener(move |view, _, _, _| view.picker_keys.cursor.go_to(pressed.clone())),
    )
}

/// A right click, and the key for it, opens what the "..." of the row opens.
fn with_menu(row: Stateful<Div>, menu: Option<RowMenu>) -> AnyElement {
    match menu {
        Some(RowMenu { build, .. }) => row
            .context_menu(move |menu, window, cx| build(menu, window, cx))
            .into_any_element(),
        None => row.into_any_element(),
    }
}

fn draw_group(group: PickerGroup, marks: &ListMarks, cx: &Context<CalendarView>) -> Div {
    let hover = SharedString::from(format!("{}-hover", group.id));
    let id = group.id.clone();
    let (tag, menu) = (group.tag, group.menu.clone());
    let (header, rows) = draw_header(group, hover.clone(), marks);
    v_flex()
        .w_full()
        .pt(px(6.))
        .group(hover)
        .when_some(tag, |group, tag| group.debug_selector(move || tag.into()))
        .child(marked(&id, with_menu(header, menu), marks, cx))
        .children(rows.into_iter().map(|row| draw_row(row, marks, cx)))
}

/// Chevron to collapse, a check box for the whole group, the title.
fn draw_header(
    group: PickerGroup,
    hover: SharedString,
    marks: &ListMarks,
) -> (Stateful<Div>, Vec<PickerRow>) {
    let (id, title, fold) = (group.id, group.title, group.fold);
    let open = !fold.collapsed;
    let is_open = {
        let fold = fold.clone();
        move |cx: &App| fold.is_open(cx)
    };
    let has_keys = marks.is_on(&id);
    // The keys fold at the box, so the box says it then.
    let box_name = match has_keys {
        true => joined([title.clone(), open_words(open)]),
        false => title.clone(),
    };
    let menu = group
        .menu
        .map(|menu| menu.button(&id, &title, hover, marks.is_chosen(&id)));
    let toggle = group.toggle;
    let (opened, closed) = (fold.clone(), fold.clone());
    let chevron = div()
        .id(SharedString::from(format!("{id}-chevron")))
        .button_named(joined([title.clone(), open_words(open)]))
        .flex_none()
        .cursor_pointer()
        .child(icon(
            if open {
                IconName::ChevronDown
            } else {
                IconName::ChevronRight
            },
            14.,
            theme::text_muted(),
        ))
        .on_fold(open, is_open, move |_, _, cx| fold.toggle(cx));
    let check = div()
        .id(SharedString::from(format!("{id}-check")))
        .role(Role::CheckBox)
        .aria_label(box_name)
        .aria_toggled(toggled(group.check))
        .when(has_keys, |check| {
            check
                .aria_active_descendant()
                .aria_expanded(open)
                .on_a11y_action(AccessibleAction::Expand, move |_, _, cx| {
                    opened.set(true, cx)
                })
                .on_a11y_action(AccessibleAction::Collapse, move |_, _, cx| {
                    closed.set(false, cx)
                })
        })
        .flex_none()
        .cursor_pointer()
        .child(check_box(group.check, theme::accent()))
        .on_press(move |_, _, cx| toggle(cx));
    let header = h_flex()
        .id(SharedString::from(id))
        .h(px(ROW_HEIGHT))
        .flex_none()
        .w_full()
        .items_center()
        .gap(px(6.))
        .child(chevron)
        .child(check)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(theme::text_label())
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text())
                .child(title),
        )
        .children(menu);
    (header, group.rows)
}

fn draw_row(row: PickerRow, marks: &ListMarks, cx: &Context<CalendarView>) -> AnyElement {
    let PickerRow { id, press, face } = row;
    let drawn = match face {
        RowFace::Calendar(face) => draw_calendar(&id, press, face, marks),
        RowFace::ShowAll(label) => draw_show_all(&id, press, label, marks),
    };
    marked(&id, drawn, marks, cx)
}

fn draw_calendar(id: &str, press: Act, face: CalendarFace, marks: &ListMarks) -> AnyElement {
    let check = if face.on {
        GroupCheck::All
    } else {
        GroupCheck::None
    };
    let (clicked, hover) = (press.clone(), SharedString::from(format!("{id}-hover")));
    let menu = face.menu.clone();
    let menu_button = face
        .menu
        .map(|menu| menu.button(id, &face.label, hover.clone(), marks.is_chosen(id)));
    let row = h_flex()
        .id(SharedString::from(id.to_owned()))
        .group(hover)
        .h(px(ROW_HEIGHT))
        .flex_none()
        .w_full()
        .items_center()
        .gap(px(8.))
        .pl(px(24.))
        .pr(px(4.))
        .rounded(px(6.))
        .cursor_pointer()
        .hover(|row| row.bg(theme::popup_hover()))
        .on_click(move |_, _, cx| clicked(cx))
        .child(
            h_flex()
                .id("calendar")
                .role(Role::CheckBox)
                .aria_label(joined([face.label.clone(), face.note.unwrap_or_default()]))
                .aria_toggled(toggled(check))
                .when(marks.is_on(id), |check| check.aria_active_descendant())
                .on_a11y_action(AccessibleAction::Click, move |_, _, cx| press(cx))
                .flex_1()
                .min_w_0()
                .gap(px(8.))
                .child(check_box(check, face.color))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(theme::text_label())
                        .text_color(theme::text())
                        .child(face.label),
                ),
        )
        .children(face.badge)
        .children(menu_button);
    with_menu(row, menu)
}

fn draw_show_all(id: &str, press: Act, label: String, marks: &ListMarks) -> AnyElement {
    div()
        .id(SharedString::from(id.to_owned()))
        .pl(px(28.))
        .h(px(ROW_HEIGHT))
        .flex_none()
        .flex()
        .items_center()
        .cursor_pointer()
        .text_size(theme::text_small())
        .text_color(theme::accent_text())
        .button_named(label.clone())
        .when(marks.is_on(id), |row| row.aria_active_descendant())
        .child(label)
        .on_press(move |_, _, cx| press(cx))
        .into_any_element()
}

fn toggled(check: GroupCheck) -> Toggled {
    match check {
        GroupCheck::All => Toggled::True,
        GroupCheck::Some => Toggled::Mixed,
        GroupCheck::None => Toggled::False,
    }
}

/// Check box in the calendar's colour: filled with a tick when on, a dash when partly on.
fn check_box(check: GroupCheck, color: Hsla) -> Div {
    div()
        .size(px(CHECK_SIZE))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(3.))
        .map(|check_box| match check {
            GroupCheck::All => {
                check_box
                    .bg(color)
                    .child(icon(IconName::Check, 10., theme::on_accent()))
            }
            GroupCheck::Some => check_box.bg(color.opacity(0.5)).child(
                div()
                    .w(px(8.))
                    .h(px(2.))
                    .rounded_full()
                    .bg(theme::on_accent()),
            ),
            // Lines stay soft: an empty box is a light fill of the calendar colour.
            GroupCheck::None => check_box.bg(color.opacity(0.22)),
        })
}
