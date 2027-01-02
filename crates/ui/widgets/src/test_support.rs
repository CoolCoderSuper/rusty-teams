//! What the tests of several crates need.

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, AppContext as _, Keystroke, TestAppContext};

/// The names of the controls that the Tab key goes to, until it comes round.
pub fn tab_round(window: AnyWindowHandle, cx: &mut TestAppContext) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    cx.update_window(window, |_, window, _| window.activate_a11y_for_test())
        .unwrap();
    for _ in 0..20 {
        let name = cx
            .update_window(window, |_, window, cx| {
                window.dispatch_keystroke(Keystroke::parse("tab").unwrap(), cx);
                window.render_frame(cx);
                window.render_frame(cx);
                let tree = window.debug_a11y_tree_json().unwrap();
                let tree: serde_json::Value = serde_json::from_str(&tree).unwrap();
                let focused = tree["gpui_focus"].as_str().unwrap_or_default();
                let label = &tree["nodes"][focused]["aria"]["label"];
                label.as_str().unwrap_or_default().to_owned()
            })
            .unwrap();
        if names.first() == Some(&name) {
            break;
        }
        names.push(name);
    }
    names
}
