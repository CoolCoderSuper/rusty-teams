//! Buttons of a row or tile that stay out of sight until somebody wants them.

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

/// Shows `control` while the mouse is over `group`, and while the Tab key is at the control or its
/// menu is used with the keyboard.
pub fn shown_when_reached(
    id: impl Into<ElementId>,
    group: impl Into<SharedString>,
    control: impl IntoElement,
) -> impl IntoElement {
    ShownWhenReached {
        id: id.into(),
        group: group.into(),
        control: control.into_any_element(),
    }
}

#[derive(IntoElement)]
struct ShownWhenReached {
    id: ElementId,
    group: SharedString,
    control: AnyElement,
}

impl RenderOnce for ShownWhenReached {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let inside = window.use_keyed_state(self.id, cx, FocusInside::new);
        let inside = inside.read(cx);
        div()
            .track_focus(&inside.handle)
            // Not `invisible`: a screen reader could not press it then.
            .opacity(0.)
            .when(
                inside.has_focus && window.last_input_was_keyboard(),
                |control| control.opacity(1.),
            )
            .group_hover(self.group, |control| control.opacity(1.))
            .child(self.control)
    }
}

/// Whether the focus is in an element. `contains_focused` says no in the frame in which a menu
/// opens, and nothing asks for another one.
struct FocusInside {
    handle: FocusHandle,
    has_focus: bool,
    _changes: [Subscription; 2],
}

impl FocusInside {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let handle = cx.focus_handle();
        let comes = cx.on_focus_in(&handle, window, |this, _, cx| this.set(true, cx));
        let goes = cx.on_focus_out(&handle, window, |this, _, _, cx| this.set(false, cx));
        Self {
            handle,
            has_focus: false,
            _changes: [comes, goes],
        }
    }

    fn set(&mut self, has_focus: bool, cx: &mut Context<Self>) {
        self.has_focus = has_focus;
        cx.notify();
    }
}
