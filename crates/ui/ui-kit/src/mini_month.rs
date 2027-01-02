//! A small month: the calendar list pane, the date picker popover and the date filters of a search.

use std::ops::{Bound, RangeBounds};
use std::rc::Rc;

use chrono::{Datelike, Duration, Months, NaiveDate, Weekday};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::list_cursor::{RING_WIDTH, round_ring};
use crate::spoken::{SpokenControl as _, joined, read_news};
use crate::theme;
use app_base::month_grid::{MONTH_GRID_DAYS, first_of_month, month_grid_start, week_number};
use app_base::ui_locale::tr;

const DAY_RING_TAG: &str = "mini-month/ring";

pub type PickDate = Rc<dyn Fn(NaiveDate, &mut Window, &mut App)>;
/// The first and the last day that can be picked.
pub type AllowedDays = (Bound<NaiveDate>, Bound<NaiveDate>);

/// Weekday initials in column order from the first day, in the app language.
pub fn weekday_letters(first_day: Weekday) -> [String; 7] {
    let mut day = first_day;
    std::array::from_fn(|_| {
        let letter = app_base::format::weekday_name(day, app_base::format::WeekdayWidth::Letter);
        day = day.succ();
        letter
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MiniMonthCell {
    pub date: NaiveDate,
    pub in_month: bool,
    /// Inside the range the grid shows.
    pub shown: bool,
    pub today: bool,
}

pub fn mini_month_cell(
    date: NaiveDate,
    month: NaiveDate,
    shown: &[NaiveDate],
    today: NaiveDate,
) -> MiniMonthCell {
    MiniMonthCell {
        date,
        in_month: date.month() == month.month() && date.year() == month.year(),
        shown: shown.contains(&date),
        today: date == today,
    }
}

fn spoken_day(cell: &MiniMonthCell) -> String {
    let today = cell.today.then(|| tr("calendar.view.today"));
    joined([
        app_base::format::weekday_long_date_label(cell.date),
        today.unwrap_or_default(),
    ])
}

/// Weekday initials and six weeks of day cells; the shown range is a band, today a circle.
/// It is one stop of the Tab key, and the arrow keys go from day to day.
#[derive(IntoElement)]
pub struct MiniMonth {
    pub id: &'static str,
    pub month: NaiveDate,
    pub shown: Vec<NaiveDate>,
    pub first_day: Weekday,
    pub today: NaiveDate,
    pub cell_size: f32,
    pub show_week_numbers: bool,
    pub allowed: AllowedDays,
    pub on_pick: PickDate,
    /// Gets the first day of the month that a key went to.
    pub on_month: PickDate,
    /// For a popover: the keyboard is at the days as soon as it opens.
    pub takes_keyboard: bool,
}

/// For a page that has the page keys, Home or End as shortcuts: they are for the days here.
pub const MONTH_KEY_CONTEXT: &str = "MiniMonth";

/// The place of the keyboard in a `MiniMonth`.
struct DayCursor {
    focus: FocusHandle,
    /// None until a key or a press chose one, and again when the keyboard goes to another control.
    day: Option<NaiveDate>,
    _blur: Subscription,
}

impl DayCursor {
    fn new(takes_keyboard: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        if takes_keyboard {
            // The popover takes it for itself first.
            cx.defer_in(window, |this, window, cx| window.focus(&this.focus, cx));
        }
        DayCursor {
            _blur: cx.on_blur(&focus, window, |this, window, _| {
                // Another window in front is a blur too.
                this.day = this.day.filter(|_| this.focus.is_focused(window));
            }),
            focus,
            day: None,
        }
    }

    fn go_to(&mut self, day: NaiveDate, cx: &mut Context<Self>) {
        self.day = Some(day);
        cx.notify();
    }

    /// From a pressed day, if the keys are in the month.
    fn go_on_from(&mut self, day: NaiveDate, window: &Window, cx: &mut Context<Self>) {
        if self.focus.is_focused(window) {
            self.go_to(day, cx);
        }
    }
}

impl RenderOnce for MiniMonth {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let cursor = window.use_keyed_state(self.id, cx, |window, cx| {
            DayCursor::new(self.takes_keyboard, window, cx)
        });
        let (focus, chosen) = (cursor.read(cx).focus.clone(), cursor.read(cx).day);
        let day = chosen
            .filter(|day| self.days().any(|drawn| drawn == *day))
            .unwrap_or_else(|| self.first_stop());
        let marked = focus.is_focused(window).then_some(day);
        let has_ring = window.last_input_was_keyboard();
        let weeks: Vec<Div> = self
            .days()
            .collect::<Vec<_>>()
            .chunks(7)
            .map(|week| self.week(week, marked, has_ring, &cursor))
            .collect();
        let name = app_base::format::month_year_label(self.month);
        v_flex()
            .id(self.id)
            .key_context(MONTH_KEY_CONTEXT)
            .group_named(name)
            .track_focus(&focus.tab_stop(true))
            .on_any_mouse_down(|_, window, _| window.prevent_default())
            .child(self.weekdays())
            .children(weeks)
            .on_key_down(move |event, window, cx| {
                if self.on_key(event, day, &cursor, window, cx) {
                    cx.stop_propagation();
                }
            })
    }
}

impl MiniMonth {
    fn days(&self) -> impl Iterator<Item = NaiveDate> + use<> {
        let start = month_grid_start(self.month, self.first_day);
        (0..MONTH_GRID_DAYS).map(move |offset| start + Duration::days(offset))
    }

    /// Where the keyboard starts: today if the page shows it, else the first day that it shows.
    fn first_stop(&self) -> NaiveDate {
        let in_month = |day: &NaiveDate| first_of_month(*day) == first_of_month(self.month);
        let today = Some(self.today).filter(in_month);
        let day = today
            .filter(|today| self.shown.contains(today))
            .or_else(|| self.shown.iter().copied().find(in_month))
            .or(today)
            .unwrap_or_else(|| first_of_month(self.month));
        nearest_allowed(day, self.allowed)
    }

    /// Whether the key was for the month. A key with Alt or Ctrl is for the page.
    fn on_key(
        &self,
        event: &KeyDownEvent,
        day: NaiveDate,
        cursor: &Entity<DayCursor>,
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        if event.keystroke.modifiers.modified() {
            return false;
        }
        let key = event.keystroke.key.as_str();
        if matches!(key, "enter" | "space") {
            if !event.is_held && self.allowed.contains(&day) {
                cursor.update(cx, |cursor, cx| cursor.go_to(day, cx));
                (self.on_pick)(day, window, cx);
            }
            return true;
        }
        let Some(to) = day_after_key(key, day, self.first_day, mirrored()) else {
            return false;
        };
        let to = nearest_allowed(to, self.allowed);
        cursor.update(cx, |cursor, cx| cursor.go_to(to, cx));
        if first_of_month(to) != first_of_month(self.month) {
            (self.on_month)(first_of_month(to), window, cx);
        }
        true
    }

    fn weekdays(&self) -> Div {
        h_flex()
            .when(self.show_week_numbers, |header| {
                header.child(div().w(px(self.week_number_width())).h(px(self.cell_size)))
            })
            .children(weekday_letters(self.first_day).map(|letter| {
                div()
                    .size(px(self.cell_size))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(theme::text_caption())
                    .text_color(theme::text_muted())
                    .child(letter)
            }))
    }

    fn week_number_width(&self) -> f32 {
        (self.cell_size - 6.).max(20.)
    }

    /// `marked` is the day with the keyboard.
    fn week(
        &self,
        week: &[NaiveDate],
        marked: Option<NaiveDate>,
        has_ring: bool,
        cursor: &Entity<DayCursor>,
    ) -> Div {
        h_flex()
            .when(self.show_week_numbers, |row| {
                row.child(
                    div()
                        .w(px(self.week_number_width()))
                        .h(px(self.cell_size))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(theme::text_caption())
                        .text_color(theme::text_muted())
                        .child(week_number(week[0], self.first_day).to_string()),
                )
            })
            .children(week.iter().map(|date| {
                let has_keyboard = marked == Some(*date);
                self.day(*date, cursor)
                    .when(has_keyboard, |day| day.aria_active_descendant())
                    // It lies around the circle, so that it shows at today too.
                    .when(has_keyboard && has_ring, |day| {
                        day.child(round_ring(DAY_RING_TAG, 0.))
                    })
            }))
    }

    fn day(&self, date: NaiveDate, cursor: &Entity<DayCursor>) -> Stateful<Div> {
        let cell = mini_month_cell(date, self.month, &self.shown, self.today);
        let allowed = self.allowed.contains(&date);
        let id = format!("{}-{date}", self.id);
        let (pick, cursor) = (self.on_pick.clone(), cursor.clone());
        div()
            .id(SharedString::from(id.clone()))
            .debug_selector(|| id)
            .button_named(spoken_day(&cell))
            .aria_toggled(cell.shown.into())
            .relative()
            .size(px(self.cell_size))
            .flex()
            .items_center()
            .justify_center()
            .when(cell.shown, |band| band.bg(theme::popup_hover()))
            .child(self.day_circle(&cell, allowed))
            .when(allowed, |day| {
                day.on_press(move |_, window, cx| {
                    cursor.update(cx, |cursor, cx| cursor.go_on_from(date, window, cx));
                    pick(date, window, cx)
                })
            })
            .when(!allowed, |day| day.aria_disabled(true))
    }

    fn day_circle(&self, cell: &MiniMonthCell, allowed: bool) -> Div {
        div()
            .size(px(self.cell_size - 2. * RING_WIDTH))
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .text_size(theme::text_small())
            .text_color(if cell.in_month && allowed {
                theme::text()
            } else {
                theme::text_faint()
            })
            .when(cell.today, |circle| {
                circle
                    .bg(theme::accent())
                    .text_color(theme::on_accent())
                    .font_weight(FontWeight::SEMIBOLD)
            })
            .when(allowed, |circle| circle.cursor_pointer())
            .when(allowed && !cell.today, |circle| {
                circle.hover(|circle| circle.bg(theme::border_strong()))
            })
            .child(cell.date.day().to_string())
    }
}

/// Left and Right go to the next day on that side, which is an earlier one on the right of a
/// mirrored interface.
fn day_after_key(
    key: &str,
    day: NaiveDate,
    first_day: Weekday,
    mirrored: bool,
) -> Option<NaiveDate> {
    let in_week = i64::from(day.weekday().days_since(first_day));
    let by_days = |days: i64| day.checked_add_signed(Duration::days(days));
    match key {
        "left" | "right" => by_days(if (key == "right") == mirrored { -1 } else { 1 }),
        "up" => by_days(-7),
        "down" => by_days(7),
        "home" => by_days(-in_week),
        "end" => by_days(6 - in_week),
        "pageup" => day.checked_sub_months(Months::new(1)),
        "pagedown" => day.checked_add_months(Months::new(1)),
        _ => None,
    }
}

fn nearest_allowed(day: NaiveDate, allowed: AllowedDays) -> NaiveDate {
    let from = match allowed.0 {
        Bound::Included(first) => day.max(first),
        _ => day,
    };
    match allowed.1 {
        Bound::Included(last) => from.min(last),
        _ => from,
    }
}

/// The name of the month and the arrows, which give the first day of the month to go to.
/// An arrow is off when that month has none of the `allowed` days.
pub fn month_header(
    month: NaiveDate,
    allowed: impl RangeBounds<NaiveDate>,
    on_move: PickDate,
) -> Div {
    let arrow = |id: &'static str, icon, tooltip, target: Option<NaiveDate>| {
        let on_move = on_move.clone();
        Button::new(id)
            .debug_selector(move || id.into())
            .small()
            .ghost()
            .icon(icon)
            .tooltip(tr(tooltip))
            .disabled(target.is_none())
            .on_click(move |_, window, cx| on_move(target.unwrap_or(month), window, cx))
    };
    let one = Months::new(1);
    let has_earlier = month.pred_opt().is_some_and(|day| allowed.contains(&day));
    let back = month.checked_sub_months(one).filter(|_| has_earlier);
    let forward = month.checked_add_months(one);
    h_flex()
        .items_center()
        .justify_between()
        .pb(px(4.))
        .child(
            read_news(
                "date-picker-month",
                app_base::format::month_year_label(month),
            )
            .pl(px(6.))
            .text_size(theme::text_body())
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme::text()),
        )
        .child(
            h_flex()
                .child(arrow(
                    "date-picker-back",
                    IconName::ChevronLeft,
                    "calendar.view.previous_month_short",
                    back,
                ))
                .child(arrow(
                    "date-picker-forward",
                    IconName::ChevronRight,
                    "calendar.view.next_month_short",
                    forward.filter(|day| allowed.contains(day)),
                )),
        )
}

#[cfg(test)]
mod tests {
    use std::ops::Bound;

    use chrono::{NaiveDate, Weekday};

    use super::{day_after_key, mini_month_cell, nearest_allowed};

    fn date(year: i32, month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, day).unwrap()
    }

    #[test]
    fn the_keys_go_over_the_end_of_a_month_and_a_year() {
        let after = |key, day| day_after_key(key, day, Weekday::Mon, false).unwrap();
        assert_eq!(after("pagedown", date(2027, 1, 31)), date(2027, 2, 28));
        assert_eq!(after("pageup", date(2028, 3, 31)), date(2028, 2, 29));
        assert_eq!(after("right", date(2026, 12, 31)), date(2027, 1, 1));
        assert_eq!(after("home", date(2026, 11, 1)), date(2026, 10, 26));
        assert_eq!(after("end", date(2026, 11, 1)), date(2026, 11, 1));
    }

    #[test]
    fn the_side_keys_follow_a_mirrored_month() {
        let day = date(2026, 11, 18);
        let after = |key| day_after_key(key, day, Weekday::Sun, true);
        assert_eq!(after("left"), Some(date(2026, 11, 19)));
        assert_eq!(after("right"), Some(date(2026, 11, 17)));
        assert_eq!(after("down"), Some(date(2026, 11, 25)));
        assert_eq!(after("a"), None);
    }

    #[test]
    fn the_keys_stop_at_the_days_that_can_be_picked() {
        let (first, last) = (date(2026, 11, 10), date(2026, 11, 20));
        let allowed = (Bound::Included(first), Bound::Included(last));
        assert_eq!(nearest_allowed(date(2026, 11, 3), allowed), first);
        assert_eq!(nearest_allowed(date(2026, 12, 20), allowed), last);
        let any = (Bound::Unbounded, Bound::Unbounded);
        assert_eq!(nearest_allowed(date(2026, 11, 3), any), date(2026, 11, 3));
    }

    #[test]
    fn mini_month_marks_the_shown_range_and_today() {
        let day = |d| NaiveDate::from_ymd_opt(2026, 11, d).unwrap();
        let shown: Vec<_> = (16..=20).map(day).collect();
        let cell = mini_month_cell(day(18), day(1), &shown, day(15));
        assert!(cell.in_month && cell.shown && !cell.today);
        let today = mini_month_cell(day(15), day(1), &shown, day(15));
        assert!(today.today && !today.shown);
        let outside = mini_month_cell(
            NaiveDate::from_ymd_opt(2026, 12, 1).unwrap(),
            day(1),
            &shown,
            day(15),
        );
        assert!(!outside.in_month);
    }
}
