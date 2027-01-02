//! Controls that belong together for the keyboard, such as the buttons of a toolbar.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gpui_kit::*;

actions!(key_group, [NextStop, PreviousStop]);

const KEY_CONTEXT: &str = "KeyGroup";

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("tab", NextStop, Some(KEY_CONTEXT)),
        KeyBinding::new("shift-tab", PreviousStop, Some(KEY_CONTEXT)),
    ]);
}

/// Gives the first control in `part` the keyboard, if there is one.
pub fn focus_first_in(
    part: &FocusHandle,
    window: &mut Window,
    cx: &mut App,
) -> Option<FocusHandle> {
    window.focus(part, cx);
    window.focus_next(cx);
    (window.focused(cx)).filter(|control| control != part && part.contains(control, window))
}

/// Gives the last control in `part` the keyboard, and says whether there is one.
pub fn focus_last_in(part: &FocusHandle, window: &mut Window, cx: &mut App) -> bool {
    let Some(first) = focus_first_in(part, window, cx) else {
        return false;
    };
    let mut last = first.clone();
    loop {
        window.focus_next(cx);
        match window.focused(cx) {
            Some(next) if next != first && part.contains(&next, window) => last = next,
            _ => break,
        }
    }
    window.focus(&last, cx);
    true
}

#[derive(Clone, Copy)]
pub enum Towards {
    Next,
    Previous,
}

impl Towards {
    pub fn step(self, window: &mut Window, cx: &mut App) {
        match self {
            Towards::Next => window.focus_next(cx),
            Towards::Previous => window.focus_prev(cx),
        }
    }

    /// The control of `part` that comes first in this direction. Says whether there is one.
    pub fn enter(self, part: &FocusHandle, window: &mut Window, cx: &mut App) -> bool {
        match self {
            Towards::Next => focus_first_in(part, window, cx).is_some(),
            Towards::Previous => focus_last_in(part, window, cx),
        }
    }
}

/// `go_on` runs instead of what the Tab key does in the rest of the window.
pub fn on_tab<E: InteractiveElement>(
    element: E,
    go_on: impl Fn(Towards, &mut Window, &mut App) + 'static,
) -> E {
    let go_on = Rc::new(go_on);
    let go_back = go_on.clone();
    element
        .key_context(KEY_CONTEXT)
        .on_action(move |_: &NextStop, window, cx| go_on(Towards::Next, window, cx))
        .on_action(move |_: &PreviousStop, window, cx| go_back(Towards::Previous, window, cx))
}

/// A toolbar or a menu whose controls are key stops. The arrow keys go round in it. It is no
/// `gpui_kit::base::Toolbar`, which is not one stop of the Tab key and knows no Escape.
#[derive(Clone)]
pub struct KeyGroup {
    focus: FocusHandle,
    wants_keyboard: Rc<Cell<bool>>,
    place: Rc<Cell<Bounds<Pixels>>>,
    /// The control with the keyboard when the group was last drawn.
    drawn_control: Rc<RefCell<Option<FocusHandle>>>,
}

/// What the Tab key does in a group.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TabIn {
    /// It goes on behind the toolbar.
    Toolbar,
    /// It stays in the menu, as long as that is open.
    Menu,
}

/// A group has far fewer controls.
const MAX_CONTROLS: usize = 200;

impl KeyGroup {
    pub fn new(cx: &App) -> Self {
        KeyGroup {
            focus: cx.focus_handle(),
            wants_keyboard: Rc::default(),
            place: Rc::default(),
            drawn_control: Rc::default(),
        }
    }

    pub fn has_keyboard(&self, window: &Window, cx: &App) -> bool {
        self.focus.contains_focused(window, cx)
    }

    /// The first control gets the keyboard as soon as the group is drawn.
    pub fn take_keyboard(&self) {
        self.wants_keyboard.set(true);
    }

    /// For a group that is not drawn after all.
    pub fn leave_keyboard(&self) {
        self.wants_keyboard.set(false);
    }

    /// A popover of a control lies elsewhere, and its keys are its own. A frame that takes the
    /// group from a cached view doesn't draw the control, and the window knows no place then.
    fn is_in_popover(&self, window: &Window, cx: &App) -> bool {
        let place = self.place.get();
        match window.focused_bounds() {
            Some(control) => !place.contains(&control.center()),
            None => *self.drawn_control.borrow() != window.focused(cx),
        }
    }

    fn step(&self, towards: Towards, window: &mut Window, cx: &mut App) {
        let before = window.focused(cx);
        towards.step(window, cx);
        if !self.has_keyboard(window, cx)
            && !towards.enter(&self.focus, window, cx)
            && let Some(before) = before
        {
            window.focus(&before, cx);
        }
    }

    fn leave(&self, towards: Towards, window: &mut Window, cx: &mut App) {
        for _ in 0..MAX_CONTROLS {
            towards.step(window, cx);
            if !self.has_keyboard(window, cx) {
                return;
            }
        }
    }

    /// `on_escape` gives the keyboard back.
    pub fn hold<E: InteractiveElement + ParentElement>(
        &self,
        element: E,
        tab: TabIn,
        on_escape: impl Fn(&mut Window, &mut App) + 'static,
    ) -> E {
        let (on_tab_key, on_arrow, wanted) = (self.clone(), self.clone(), self.clone());
        let takes_keyboard = canvas(
            move |bounds, window, cx| {
                wanted.place.set(bounds);
                let is_drawn = window.focused_bounds().is_some();
                let control = window.focused(cx).filter(|_| is_drawn);
                wanted.drawn_control.replace(control);
                if wanted.wants_keyboard.take() {
                    // The window knows the controls once they are drawn.
                    window.defer(cx, move |window, cx| {
                        let before = window.focused(cx);
                        if focus_first_in(&wanted.focus, window, cx).is_none()
                            && let Some(before) = before
                        {
                            window.focus(&before, cx);
                        }
                    });
                }
            },
            |_, _, _, _| {},
        );
        on_tab(
            element.track_focus(&self.focus),
            move |towards, window, cx| match tab {
                TabIn::Toolbar if on_tab_key.is_in_popover(window, cx) => cx.propagate(),
                TabIn::Toolbar => on_tab_key.leave(towards, window, cx),
                TabIn::Menu => on_tab_key.step(towards, window, cx),
            },
        )
        .on_key_down(move |event, window, cx| {
            if event.keystroke.modifiers.modified()
                || (tab == TabIn::Toolbar && on_arrow.is_in_popover(window, cx))
            {
                return;
            }
            match (reading_key(&event.keystroke.key), tab) {
                ("up", _) | ("left", TabIn::Toolbar) => {
                    on_arrow.step(Towards::Previous, window, cx)
                }
                ("down", _) | ("right", TabIn::Toolbar) => on_arrow.step(Towards::Next, window, cx),
                ("escape", _) => on_escape(window, cx),
                _ => return,
            }
            cx.stop_propagation();
        })
        // A click between the controls leaves the keyboard where it is.
        .on_any_mouse_down(|_, window, _| window.prevent_default())
        .child(takes_keyboard.absolute().inset_0())
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{
        App, AppContext as _, Context, InteractiveElement as _, IntoElement, Keystroke,
        ParentElement as _, Render, Styled as _, TestAppContext, Window, WindowOptions, div, px,
    };

    use gpui_kit::test::TestWindowExt as _;

    use super::{KeyGroup, TabIn, bind_keys};

    const CONTROL: gpui_kit::Pixels = px(20.);

    struct Groups {
        outside: gpui_kit::FocusHandle,
        group: KeyGroup,
        controls: Vec<gpui_kit::FocusHandle>,
        tab: TabIn,
    }

    impl Render for Groups {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let outside = self.outside.clone();
            let controls = (self.controls.iter())
                .map(|control| div().size(CONTROL).track_focus(control))
                .collect::<Vec<_>>();
            let group = div().flex().children(controls);
            let back = move |window: &mut Window, cx: &mut App| window.focus(&outside, cx);
            div()
                .size_full()
                .child(div().size(CONTROL).track_focus(&self.outside))
                .child(self.group.hold(group, self.tab, back))
        }
    }

    /// Presses the keys in a group of this many controls, from the first one on. Tells which
    /// control has the keyboard after each key, `None` outside the group.
    fn walk(
        cx: &mut TestAppContext,
        tab: TabIn,
        count: usize,
        keys: &[&str],
    ) -> Vec<Option<usize>> {
        cx.update(bind_keys);
        let (handle, groups) = cx.update(|cx| {
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                let stop = |cx: &App| cx.focus_handle().tab_index(0).tab_stop(true);
                let outside = stop(cx);
                window.focus(&outside, cx);
                let group = KeyGroup::new(cx);
                group.take_keyboard();
                cx.new(|cx| Groups {
                    outside,
                    group,
                    controls: (0..count).map(|_| stop(cx)).collect(),
                    tab,
                })
            })
            .unwrap()
        });
        let mut places = Vec::new();
        for key in keys {
            cx.update_window(handle, |_, window, cx| window.render_frame(cx))
                .unwrap();
            cx.run_until_parked();
            cx.update_window(handle, |_, window, cx| {
                window.render_frame(cx);
                window.dispatch_keystroke(Keystroke::parse(key).unwrap(), cx);
                let controls = &groups.read(cx).controls;
                places.push((controls.iter()).position(|control| control.is_focused(window)));
            })
            .unwrap();
        }
        places
    }

    #[gpui_kit::test]
    fn the_arrows_go_round_and_tab_leaves_a_toolbar(cx: &mut TestAppContext) {
        let keys = ["right", "down", "right", "left", "tab"];
        let places = walk(cx, TabIn::Toolbar, 3, &keys);
        assert_eq!(places, [Some(1), Some(2), Some(0), Some(2), None]);
    }

    #[gpui_kit::test]
    fn tab_stays_in_a_menu_until_escape(cx: &mut TestAppContext) {
        let keys = ["tab", "tab", "shift-tab", "up", "right", "escape"];
        let places = walk(cx, TabIn::Menu, 2, &keys);
        assert_eq!(places, [Some(1), Some(0), Some(1), Some(0), Some(0), None]);
    }

    #[gpui_kit::test]
    fn a_group_without_controls_takes_no_keyboard(cx: &mut TestAppContext) {
        assert_eq!(walk(cx, TabIn::Menu, 0, &["a"]), [None]);
    }
}
