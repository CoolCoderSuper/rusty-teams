#[cfg(windows)]
use super::{Native, clipped_parts};
use super::{PERSONAL_SITE, SHAREPOINT_DOMAIN, TEAM_SITES, trusted_https_url};
use session::trusted_url::HostRule;

const LOOP_HOSTS: [HostRule; 3] = [
    HostRule::Domain(SHAREPOINT_DOMAIN),
    HostRule::Exact("loop.cloud.microsoft"),
    HostRule::Exact("loop.microsoft.com"),
];
#[cfg(windows)]
use gpui_kit::*;

/// Only explicit component links may navigate a signed-in view automatically.
/// Keep the sharing query intact so SharePoint can resolve its opaque link.
pub fn loop_url(raw: &str) -> Option<String> {
    let url = trusted_https_url(raw, &LOOP_HOSTS)?;
    if matches!(
        url.host_str()?,
        "loop.cloud.microsoft" | "loop.microsoft.com"
    ) {
        return url
            .path()
            .strip_prefix("/p/")
            .is_some_and(|id| !id.trim_matches('/').is_empty())
            .then(|| url.to_string());
    }
    if url.host_str()? == SHAREPOINT_DOMAIN {
        return None;
    }
    let path = url.path().to_ascii_lowercase();
    let shared = path
        .strip_prefix("/:fl:/")
        .is_some_and(|rest| !rest.trim_matches('/').is_empty());
    let file = (path.ends_with(".loop") || path.ends_with(".fluid"))
        && std::iter::once(PERSONAL_SITE)
            .chain(TEAM_SITES)
            .any(|prefix| {
                path.strip_prefix(prefix)
                    .and_then(|rest| rest.split_once('/'))
                    .is_some_and(|(site, _)| !site.is_empty())
            });
    (shared || file).then(|| url.to_string())
}

// Preserve the opaque SharePoint sharing URL byte for byte. Office's
// embedview action can send Fluid links back through authentication.
fn viewer_url(raw: &str) -> Option<String> {
    let mut url = trusted_https_url(&loop_url(raw)?, &LOOP_HOSTS)?;
    let is_override = |key: &str| {
        ["login_hint", "action", "web"]
            .iter()
            .any(|name| key.eq_ignore_ascii_case(name))
    };
    if url.query_pairs().any(|(key, _)| is_override(&key)) {
        let pairs: Vec<_> = url
            .query()
            .unwrap_or_default()
            .split('&')
            .filter(|pair| !pair.is_empty())
            .zip(url.query_pairs())
            .filter_map(|(raw, (key, _))| (!is_override(&key)).then_some(raw))
            .collect();
        let query = pairs.join("&");
        url.set_query((!query.is_empty()).then_some(&query));
    }
    Some(url.into())
}

#[cfg(windows)]
#[derive(Default)]
struct Components {
    cards: std::collections::HashMap<(WindowId, SharedString), Component>,
    covered: std::collections::HashSet<WindowId>,
}

#[cfg(windows)]
impl Global for Components {}

#[cfg(windows)]
struct Component {
    url: String,
    account: String,
    native: Option<Native>,
    // Allow the old editor to finish syncing without reusing its current page.
    retired: Option<Native>,
    _refresh: Task<()>,
    painted: bool,
    reader: std::rc::Rc<std::cell::RefCell<Reader>>,
}

#[cfg(windows)]
#[derive(IntoElement)]
pub struct LoopTitle {
    pub key: SharedString,
    pub url: String,
    pub fallback: String,
}

#[cfg(windows)]
#[derive(Default)]
struct Reader {
    document: Option<super::loop_document::Document>,
    editing: bool,
    reload: bool,
    unavailable: bool,
}

#[cfg(windows)]
fn reader(
    key: &SharedString,
    url: &str,
    window: &Window,
    cx: &App,
) -> Option<std::rc::Rc<std::cell::RefCell<Reader>>> {
    let view = cx
        .try_global::<Components>()?
        .cards
        .get(&(window.window_handle().window_id(), key.clone()))?;
    let identity = cx
        .try_global::<crate::app_state::AppHandle>()
        .map(|app| app.0.read(cx).own_email.as_str())
        .unwrap_or_default();
    (view.url == viewer_url(url)? && view.account == identity).then(|| view.reader.clone())
}

#[cfg(windows)]
impl RenderOnce for LoopTitle {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        reader(&self.key, &self.url, window, cx)
            .and_then(|state| {
                state
                    .borrow()
                    .document
                    .as_ref()
                    .map(|doc| doc.title.clone())
            })
            .filter(|title| !title.is_empty())
            .unwrap_or(self.fallback)
    }
}

#[cfg(windows)]
#[derive(IntoElement)]
pub struct LoopEdit {
    pub key: SharedString,
    pub url: String,
}

#[cfg(windows)]
impl RenderOnce for LoopEdit {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        use crate::{i18n::tr, theme};
        let Some(state) = reader(&self.key, &self.url, window, cx) else {
            return div().into_any_element();
        };
        let editing = state.borrow().editing;
        if state.borrow().document.is_none() && !state.borrow().unavailable && !editing {
            return div().into_any_element();
        }
        div()
            .id(SharedString::from(format!("{}-loop-edit", self.key)))
            .cursor_pointer()
            .flex_none()
            .text_size(px(12.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme::accent_text())
            .rounded(px(5.))
            .px(px(9.))
            .py(px(4.))
            .hover(|el| el.bg(theme::row_hover()))
            .child(tr(if editing {
                "common.done"
            } else {
                "app_menu.menu_edit"
            }))
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                if editing {
                    state.borrow_mut().finish_edit();
                } else {
                    state.borrow_mut().editing = true;
                }
                window.refresh();
            })
            .into_any_element()
    }
}

#[cfg(windows)]
#[derive(IntoElement)]
pub struct LoopBody {
    pub key: SharedString,
    pub url: String,
}

#[cfg(windows)]
impl RenderOnce for LoopBody {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        use crate::{
            i18n::tr,
            render::{Block, render_blocks},
            theme,
        };
        use gpui_kit::component::scroll::ScrollableElement as _;
        let id = format!("{}-loop-body", self.key);
        let body = div()
            .id(SharedString::from(id.clone()))
            .size_full()
            .min_h_0()
            .px(px(24.))
            .py(px(8.))
            .text_size(px(14.))
            .line_height(px(20.))
            .text_color(theme::text());
        if let Some(state) = reader(&self.key, &self.url, window, cx) {
            let view = state.borrow();
            if view.editing {
                return div().into_any_element();
            }
            if let Some(doc) = &view.document {
                return body
                    .children(
                        doc.blocks
                            .chunk_by(|_, next| !matches!(next, Block::Heading { .. }))
                            .enumerate()
                            .map(|(index, group)| {
                                div().w_full().pb(px(24.)).child(render_blocks(
                                    group,
                                    &format!("{id}-{index}"),
                                    false,
                                    cx,
                                ))
                            }),
                    )
                    .overflow_y_scrollbar()
                    .into_any_element();
            }
            if view.unavailable {
                let url = self.url;
                return body
                    .cursor_pointer()
                    .text_color(theme::accent_text())
                    .child(tr("text_viewer.open_in_browser"))
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        app_base::open_link::open_url(cx, &url);
                    })
                    .into_any_element();
            }
        }
        body.text_color(theme::text_muted())
            .child(tr("calendar.view.loading"))
            .into_any_element()
    }
}

#[cfg(windows)]
impl Drop for Component {
    fn drop(&mut self) {
        if let Some(native) = &self.native {
            native.close();
        }
        if let Some(native) = &self.retired {
            native.close();
        }
    }
}

#[cfg(windows)]
impl Reader {
    fn finish_edit(&mut self) {
        self.editing = false;
        self.reload = true;
    }
}

#[cfg(windows)]
impl Components {
    fn leave(&mut self, window: WindowId) {
        self.covered.remove(&window);
        self.cards.retain(|(id, _), _| *id != window);
    }

    fn finish(&mut self, window: WindowId) {
        if !self.covered.contains(&window) {
            self.cards.retain(|(id, _), component| {
                *id != window || std::mem::take(&mut component.painted)
            });
        }
    }
}

#[cfg(windows)]
pub(super) fn stop(window: WindowId, cx: &mut App) {
    if cx.has_global::<Components>() {
        cx.global_mut::<Components>().leave(window);
    }
}

#[cfg(windows)]
pub(crate) fn obscure(window: &Window, covered: bool, cx: &mut App) {
    let id = window.window_handle().window_id();
    let views = components(cx);
    if !covered {
        views.covered.remove(&id);
    } else if views.covered.insert(id) {
        for ((owner, _), component) in &views.cards {
            if *owner == id
                && let Some(native) = &component.native
            {
                native.place(Bounds::default(), &[], window.scale_factor(), false);
            }
        }
    }
}

#[cfg(windows)]
fn components(cx: &mut App) -> &mut Components {
    if !cx.has_global::<Components>() {
        cx.on_window_closed(|cx, id| stop(id, cx)).detach();
    }
    cx.default_global::<Components>()
}

#[cfg(windows)]
pub(super) fn finish_frame(window: WindowId, cx: &mut App) {
    if cx.has_global::<Components>() {
        cx.global_mut::<Components>().finish(window);
    }
}

#[cfg(windows)]
pub fn loop_slot(
    key: SharedString,
    url: String,
    overlay: fn(&App) -> (bool, Option<Bounds<Pixels>>),
) -> impl IntoElement {
    canvas(
        |bounds, window, _| window.content_mask().bounds.intersect(&bounds),
        move |bounds, visible, window, cx| {
            let owner = window.window_handle().window_id();
            if components(cx).covered.contains(&owner) {
                return;
            }
            let (_, menu) = overlay(cx);
            if visible.size.height <= px(0.) || visible.size.width <= px(0.) {
                return;
            }
            let mut hidden = clipped_parts(bounds, visible);
            hidden.extend(menu);
            let key = (window.window_handle().window_id(), key);
            let identity = cx
                .try_global::<crate::app_state::AppHandle>()
                .map(|app| app.0.read(cx).own_email.as_str())
                .unwrap_or_default();
            let identity = identity.to_owned();
            let Some(url) = viewer_url(&url) else {
                return;
            };
            let engine = cx
                .try_global::<crate::app_state::AppHandle>()
                .and_then(|app| app.0.read(cx).engine.clone());
            let async_cx = cx.to_async();
            let components = &mut components(cx).cards;
            // Timeline indices can be reused after paging or a message edit.
            if components
                .get(&key)
                .is_some_and(|component| component.url != url || component.account != identity)
            {
                components.remove(&key);
            }
            // Recent can navigate the editor to a different document. Reload
            // the original sharing link on Done. Never display editor snapshots.
            let mut retired = None;
            if components
                .get(&key)
                .is_some_and(|c| c.reader.borrow().reload)
                && let Some(mut old) = components.remove(&key)
            {
                retired = old.native.take();
                if let Some(native) = &retired {
                    native.place(bounds, &hidden, window.scale_factor(), false);
                }
            }
            let component = match components.entry(key) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    let reader = std::rc::Rc::new(std::cell::RefCell::new(Reader::default()));
                    let current = std::rc::Rc::downgrade(&reader);
                    let link = url.clone();
                    let refresh = async_cx.spawn(async move |cx| {
                        loop {
                            let result = if let Some(engine) = engine.clone() {
                                let link = link.clone();
                                crate::runtime::spawn(async move {
                                    tokio::time::timeout(
                                        std::time::Duration::from_secs(20),
                                        chatsvc::loop_reader::read(
                                            engine.remote().session(),
                                            &link,
                                        ),
                                    )
                                    .await
                                    .ok()
                                    .flatten()
                                })
                                .await
                                .ok()
                                .flatten()
                            } else {
                                None
                            };
                            let Some(state) = current.upgrade() else {
                                break;
                            };
                            if state.borrow().editing {
                                break;
                            }
                            let doc = result.as_deref().and_then(|raw| {
                                super::loop_document::decode_with_link(raw, Some(&link))
                            });
                            let unavailable = doc.is_none();
                            {
                                let mut view = state.borrow_mut();
                                view.document = doc;
                                view.unavailable = unavailable;
                            }
                            cx.update(|cx| cx.refresh_windows());
                            if unavailable {
                                break;
                            }
                            drop(state);
                            cx.background_executor()
                                .timer(std::time::Duration::from_secs(30))
                                .await;
                            if current.upgrade().is_none_or(|r| r.borrow().editing) {
                                break;
                            }
                        }
                    });
                    entry.insert(Component {
                        reader,
                        url,
                        account: identity,
                        native: None,
                        retired,
                        _refresh: refresh,
                        painted: false,
                    })
                }
            };
            component.painted = true;
            // Allocate the editor only on explicit interaction. Keep it alive
            // until the card leaves the viewport so pending edits can sync.
            let editing = component.reader.borrow().editing;
            if editing && component.native.is_none() {
                if let Some(previous) = component.retired.take() {
                    previous.close();
                }
                let Some((native, mut events)) = Native::app(
                    &component.url,
                    webview::AppDocument::LoopComponent {
                        account: component.account.clone(),
                    },
                    window,
                ) else {
                    component.reader.borrow_mut().finish_edit();
                    window.refresh();
                    return;
                };
                let current = std::rc::Rc::downgrade(&component.reader);
                async_cx
                    .spawn(async move |cx| {
                        while let Some(event) = events.recv().await {
                            if matches!(
                                event,
                                webview::EmbedEvent::Closed | webview::EmbedEvent::TabFailed
                            ) {
                                break;
                            }
                        }
                        // An asynchronous startup failure must also release edit mode.
                        if let Some(state) = current.upgrade() {
                            state.borrow_mut().finish_edit();
                            cx.update(|cx| cx.refresh_windows());
                        }
                    })
                    .detach();
                component.native = Some(native);
            }
            if let Some(native) = &component.native {
                native.place(bounds, &hidden, window.scale_factor(), editing);
            }
        },
    )
    .absolute()
    .inset_0()
}

#[cfg(test)]
mod tests {
    use super::loop_url;

    #[cfg(windows)]
    fn card() -> super::Component {
        super::Component {
            url: "https://tenant.sharepoint.com/:fl:/demo".to_owned(),
            account: String::new(),
            native: None,
            retired: None,
            _refresh: gpui_kit::Task::ready(()),
            painted: false,
            reader: Default::default(),
        }
    }

    #[cfg(windows)]
    #[test]
    fn modal_frames_and_other_windows_leave_the_editor_alive() {
        let a = gpui_kit::WindowId::from(1u64);
        let b = gpui_kit::WindowId::from(2u64);
        let mut views = super::Components::default();
        let key = (a, gpui_kit::SharedString::from("same"));
        let first = card();
        let reader = first.reader.clone();
        reader.borrow_mut().editing = true;
        views.cards.insert(key.clone(), first);
        views.cards.insert((b, key.1.clone()), card());
        views.covered.insert(a);
        for _ in 0..10 {
            views.finish(a);
        }
        views.leave(b);
        assert_eq!(views.cards.len(), 1);
        assert!(std::rc::Rc::ptr_eq(&views.cards[&key].reader, &reader));
        assert!(reader.borrow().editing);
        views.covered.remove(&a);
        views.finish(a);
        assert!(views.cards.is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn done_or_editor_failure_requests_a_fresh_read_of_the_original_link() {
        let component = card();
        let mut reader = component.reader.borrow_mut();
        reader.editing = true;
        reader.finish_edit();
        assert!(!reader.editing);
        assert!(reader.reload);
        assert_eq!(component.url, "https://tenant.sharepoint.com/:fl:/demo");
    }

    #[test]
    fn viewer_preserves_sharing_parameter_encoding_and_removes_account_overrides() {
        let original =
            "https://tenant.sharepoint.com/:fl:/g/demo?nav=a%2Bb%2F%3D%3D&other=one%20two";
        assert_eq!(super::viewer_url(original).as_deref(), Some(original));
        assert_eq!(
            super::viewer_url(&format!("{original}&ACTION=edit&login_hint=other")).as_deref(),
            Some(original)
        );
        let viewer = super::viewer_url(
            "https://tenant.sharepoint.com/:fl:/demo?e=abc&login_hint=wrong&action=edit",
        )
        .unwrap();
        assert_eq!(viewer, "https://tenant.sharepoint.com/:fl:/demo?e=abc");
    }

    #[test]
    fn preserves_component_links_and_rejects_other_navigation() {
        for url in [
            "https://tenant.sharepoint.com/:fl:/g/personal/example/id?e=demo",
            "https://tenant.sharepoint.com/sites/team/Notes.Loop?web=1",
            "https://loop.cloud.microsoft/p/sample",
            "https://tenant-my.sharepoint.com/personal/demo/Notes.fluid",
        ] {
            assert_eq!(loop_url(url).as_deref(), Some(url));
        }
        for url in [
            "https://loop.cloud.microsoft/p/",
            "https://loop.cloud.microsoft/login",
            "https://loop.cloud.microsoft.evil.example/p/sample",
            "https://tenant.sharepoint.com.evil.example/:fl:/demo",
            "https://other.example@tenant.sharepoint.com/:fl:/demo",
            "http://tenant.sharepoint.com/:fl:/demo",
            "https://tenant.sharepoint.com:444/:fl:/demo",
            "https://sharepoint.com/:fl:/demo",
            "https://tenant.sharepoint.com/:fl:/",
            "https://tenant.sharepoint.com/sites/team/document.docx?path=notes.loop",
            "https://tenant.sharepoint.com/_layouts/notes.loop",
        ] {
            assert!(loop_url(url).is_none(), "{url}");
        }
    }
}
