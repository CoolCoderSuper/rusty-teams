//! The arrow keys and Enter in the menus of the format bar. The text keeps the focus meanwhile.

use std::ops::Range;

use gpui_kit::*;
use teams_core::{FormatState, LineKind, PICKER_COLUMNS, PICKER_ROWS};

use super::Composer;
use super::format_menus::{FONT_SIZES, FormatPopup, PARAGRAPH_STYLES, SWATCH_COLUMNS};
use super::table::{CellFormat, TablePicker};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MenuKey {
    Up,
    Down,
    Left,
    Right,
}

impl MenuKey {
    /// With an interface from right to left the next one is at the left.
    fn in_reading_direction(self) -> Self {
        match self {
            MenuKey::Left if mirrored() => MenuKey::Right,
            MenuKey::Right if mirrored() => MenuKey::Left,
            key => key,
        }
    }

    /// Where the keys start when no row is picked yet.
    fn first_row(self, count: usize) -> usize {
        match self {
            MenuKey::Down | MenuKey::Right => 0,
            MenuKey::Up | MenuKey::Left => count - 1,
        }
    }
}

/// The row after `row` in a list of `count`, which goes round.
fn step_in_list(row: usize, count: usize, key: MenuKey) -> usize {
    match key {
        MenuKey::Up => (row + count - 1) % count,
        MenuKey::Down => (row + 1) % count,
        MenuKey::Left | MenuKey::Right => row,
    }
}

/// The color after `row`. The last row has one wide button, which takes the color away.
fn step_in_swatches(row: usize, count: usize, key: MenuKey) -> usize {
    let clear = count - 1;
    match key {
        MenuKey::Left => (row + count - 1) % count,
        MenuKey::Right => (row + 1) % count,
        MenuKey::Up if row == clear => clear - SWATCH_COLUMNS,
        MenuKey::Up => row.checked_sub(SWATCH_COLUMNS).unwrap_or(clear),
        MenuKey::Down if row == clear => 0,
        MenuKey::Down => (row + SWATCH_COLUMNS).min(clear),
    }
}

impl TablePicker {
    fn step(&mut self, key: MenuKey) {
        match key {
            MenuKey::Up => self.rows = self.rows.saturating_sub(1).max(1),
            MenuKey::Down => self.rows = (self.rows + 1).min(PICKER_ROWS),
            MenuKey::Left => self.columns = self.columns.saturating_sub(1).max(1),
            MenuKey::Right => self.columns = (self.columns + 1).min(PICKER_COLUMNS),
        }
    }
}

impl Composer {
    /// The user goes on in the text, or something else opens that takes the keys.
    pub(super) fn close_menus_with_keys(&mut self) {
        self.format_popup = None;
        self.table_picker = None;
        self.table_menu = None;
    }

    /// The row of an open format menu that Enter picks: the one the keys went to, else what the
    /// text has now. `None` when the text has several or something that is not in the menu.
    pub(super) fn format_menu_row(
        &self,
        popup: FormatPopup,
        cell: Option<&CellFormat>,
        cx: &App,
    ) -> Option<usize> {
        if self.format_menu_row.is_some() {
            return self.format_menu_row;
        }
        match popup {
            FormatPopup::ParagraphStyle => {
                let style = self.paragraph_style(&self.selection(cx))?;
                (PARAGRAPH_STYLES.iter()).position(|(level, _)| *level == style)
            }
            FormatPopup::FontSize => (FONT_SIZES.iter())
                .position(|(_, size, _)| self.size_state(*size, cell, cx) == FormatState::On),
            FormatPopup::Highlight | FormatPopup::FontColor => {
                let palette = popup.palette();
                match self.current_color(popup, cell, cx) {
                    Some(color) => palette.iter().position(|swatch| swatch.color == color),
                    None => (!self.has_some_color(popup, cell, cx)).then_some(palette.len()),
                }
            }
        }
    }

    /// The style that all lines of the selection have. A list or a quote has none of the menu.
    fn paragraph_style(&self, selection: &Range<usize>) -> Option<Option<u8>> {
        let first = self.draft.line_at(selection.start);
        let last = self
            .draft
            .line_at(selection.end.saturating_sub(1).max(selection.start));
        let mut styles = self.draft.lines()[first..=last]
            .iter()
            .map(|line| match line {
                LineKind::Text => Some(None),
                LineKind::Heading(level) => Some(Some(*level)),
                _ => None,
            });
        let style = styles.next()??;
        styles.all(|other| other == Some(style)).then_some(style)
    }

    /// `false` leaves the key to the text.
    pub(super) fn step_in_menu(
        &mut self,
        key: MenuKey,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = key.in_reading_direction();
        if let Some(menu) = self.table_menu.as_mut() {
            match key {
                MenuKey::Up => menu.step(-1),
                MenuKey::Down => menu.step(1),
                MenuKey::Left | MenuKey::Right => {}
            }
            cx.notify();
            return true;
        }
        if !self.format_menu_drawn.get() {
            return false;
        }
        if let Some(picker) = self.table_picker.as_mut() {
            picker.step(key);
            cx.notify();
            return true;
        }
        let Some(popup) = self.format_popup else {
            return false;
        };
        let cell = self.cell_format(window, cx);
        let count = match popup {
            FormatPopup::ParagraphStyle => PARAGRAPH_STYLES.len(),
            FormatPopup::FontSize => FONT_SIZES.len(),
            FormatPopup::Highlight | FormatPopup::FontColor => popup.palette().len() + 1,
        };
        let row = match self.format_menu_row(popup, cell.as_ref(), cx) {
            None => key.first_row(count),
            Some(row) if popup.has_swatches() => step_in_swatches(row, count, key),
            Some(row) => step_in_list(row, count, key),
        };
        self.format_menu_row = Some(row);
        cx.notify();
        true
    }

    /// `false` leaves Enter to the text.
    pub(super) fn accept_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.table_menu.is_some() {
            self.accept_table_menu(None, window, cx);
            return true;
        }
        if !self.format_menu_drawn.get() {
            return false;
        }
        if let Some(picker) = &self.table_picker {
            let (rows, columns) = (picker.rows, picker.columns);
            self.insert_table(rows, columns, window, cx);
            return true;
        }
        let Some(popup) = self.format_popup else {
            return false;
        };
        let cell = self.cell_format(window, cx);
        let Some(row) = self.format_menu_row(popup, cell.as_ref(), cx) else {
            self.close_menus_with_keys();
            cx.notify();
            return true;
        };
        match popup {
            FormatPopup::ParagraphStyle => {
                self.set_paragraph_style(PARAGRAPH_STYLES[row].0, window, cx)
            }
            FormatPopup::FontSize => self.apply_font_size(FONT_SIZES[row].0, window, cx),
            FormatPopup::Highlight | FormatPopup::FontColor => {
                let color = popup.palette().get(row).map(|swatch| swatch.color);
                self.apply_color(popup, color, window, cx)
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::set_mirrored_on_this_thread;

    use super::{MenuKey, step_in_list, step_in_swatches};

    #[test]
    fn left_and_right_follow_the_side_where_reading_starts() {
        set_mirrored_on_this_thread(Some(true));
        let keys = [MenuKey::Left, MenuKey::Right, MenuKey::Up].map(MenuKey::in_reading_direction);
        set_mirrored_on_this_thread(None);
        assert_eq!(keys, [MenuKey::Right, MenuKey::Left, MenuKey::Up]);
    }

    #[test]
    fn the_arrows_go_round_in_a_list() {
        assert_eq!(step_in_list(0, 3, MenuKey::Up), 2);
        assert_eq!(step_in_list(2, 3, MenuKey::Down), 0);
        assert_eq!(step_in_list(1, 3, MenuKey::Left), 1);
    }

    #[test]
    fn the_arrows_reach_every_color_and_the_button_below() {
        let step = |row, key| step_in_swatches(row, 9, key);
        assert_eq!(step(1, MenuKey::Down), 5);
        assert_eq!(step(5, MenuKey::Down), 8);
        assert_eq!(step(8, MenuKey::Down), 0);
        assert_eq!(step(2, MenuKey::Up), 8);
        assert_eq!(step(8, MenuKey::Up), 4);
        assert_eq!(step(7, MenuKey::Right), 8);
        assert_eq!(step(0, MenuKey::Left), 8);
    }
}
