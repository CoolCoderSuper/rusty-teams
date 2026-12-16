use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::Once;

use session::trusted_url::{MICROSOFT_HOSTS, is_trusted_https_url};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    CreateCoreWebView2ControllerCompletedHandler, CreateCoreWebView2EnvironmentCompletedHandler,
    NavigationCompletedEventHandler, NavigationStartingEventHandler,
    NewWindowRequestedEventHandler, SourceChangedEventHandler, take_pwstr,
};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, CombineRgn, CreateRectRgn, DeleteObject, HGDIOBJ, RGN_DIFF, SetWindowRgn,
};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, HRESULT, HSTRING, Interface, PCWSTR, PWSTR, w};

use crate::embed::{EmbedEvent, EmbedSpec};
use crate::geometry::{EmbedBounds, local_cutouts};
use crate::host::environment_options;
use crate::host_dialog::block_app_launch;

const CONTAINER_CLASS: PCWSTR = w!("RustyTeamsEmbedContainer");
const OWNER_SUBCLASS_ID: usize = 0x5254_4542;
static REGISTER_CONTAINER_CLASS: Once = Once::new();

thread_local! {
    static OPEN_EMBEDS: RefCell<Vec<Weak<RefCell<EmbedState>>>> = const { RefCell::new(Vec::new()) };
}

enum Environment {
    Idle,
    Creating(Vec<SharedEmbed>),
    Ready(ICoreWebView2Environment),
}

struct HostInner {
    user_data_folder: PathBuf,
    /// Must equal the sign-in host's option: WebView2 allows one environment per folder.
    os_sso: bool,
    environment: RefCell<Environment>,
}

struct EmbedView {
    controller: ICoreWebView2Controller,
    webview: ICoreWebView2,
}

pub enum AppDocument {
    LoopComponent {
        account: String,
    },
    Local {
        html: String,
        reply: Box<dyn Fn(&str) -> Vec<String>>,
    },
    Teams {
        content_url: String,
    },
}

struct EmbedState {
    spec: EmbedSpec,
    app_html: Option<AppDocument>,
    container: HWND,
    view: Option<EmbedView>,
    bounds: Option<EmbedBounds>,
    visible: bool,
    cutouts: Vec<EmbedBounds>,
    closed: bool,
    events: UnboundedSender<EmbedEvent>,
}

type SharedEmbed = Rc<RefCell<EmbedState>>;

/// Creates embedded WebView2 views on the calling thread, which must pump Win32 messages.
#[derive(Clone)]
pub struct EmbedHost {
    inner: Rc<HostInner>,
}

#[derive(Clone)]
pub struct MainEmbed {
    state: SharedEmbed,
}

impl EmbedHost {
    pub fn new(user_data_folder: PathBuf, os_sso: bool) -> Self {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        EmbedHost {
            inner: Rc::new(HostInner {
                user_data_folder,
                os_sso,
                environment: RefCell::new(Environment::Idle),
            }),
        }
    }

    pub fn open(&self, spec: EmbedSpec) -> Option<(MainEmbed, UnboundedReceiver<EmbedEvent>)> {
        self.open_inner(spec, None)
    }

    pub fn open_app(
        &self,
        spec: EmbedSpec,
        html: AppDocument,
    ) -> Option<(MainEmbed, UnboundedReceiver<EmbedEvent>)> {
        self.open_inner(spec, Some(html))
    }

    fn open_inner(
        &self,
        spec: EmbedSpec,
        app_html: Option<AppDocument>,
    ) -> Option<(MainEmbed, UnboundedReceiver<EmbedEvent>)> {
        let owner = HWND(spec.parent as *mut _);
        let container = create_container(owner).ok()?;
        follow_owner(owner);
        let (events, receiver) = unbounded_channel();
        let state = Rc::new(RefCell::new(EmbedState {
            spec,
            app_html,
            container,
            view: None,
            bounds: None,
            visible: false,
            cutouts: Vec::new(),
            closed: false,
            events,
        }));
        OPEN_EMBEDS.with(|embeds| {
            let mut embeds = embeds.borrow_mut();
            embeds.retain(|embed| embed.strong_count() > 0);
            embeds.push(Rc::downgrade(&state));
        });
        self.request_controller(&state);
        Some((MainEmbed { state }, receiver))
    }

    fn request_controller(&self, embed: &SharedEmbed) {
        let ready = match &mut *self.inner.environment.borrow_mut() {
            Environment::Ready(environment) => Some(environment.clone()),
            Environment::Creating(waiting) => {
                waiting.push(embed.clone());
                return;
            }
            environment @ Environment::Idle => {
                *environment = Environment::Creating(vec![embed.clone()]);
                None
            }
        };
        match ready {
            Some(environment) => create_controller(&environment, embed),
            None => start_environment(&self.inner),
        }
    }
}

impl MainEmbed {
    pub fn place(&self, bounds: EmbedBounds, visible: bool) {
        {
            let mut state = self.state.borrow_mut();
            state.bounds = Some(bounds);
            state.visible = visible;
        }
        layout(&self.state);
    }

    pub fn set_cutouts(&self, cutouts: Vec<EmbedBounds>) {
        self.state.borrow_mut().cutouts = cutouts;
        layout(&self.state);
    }

    pub fn navigate(&self, url: String) {
        let webview = {
            let mut state = self.state.borrow_mut();
            match &state.view {
                Some(view) => Some((view.webview.clone(), url)),
                None => {
                    state.spec.url = url;
                    None
                }
            }
        };
        if let Some((webview, url)) = webview {
            unsafe {
                let _ = webview.Navigate(&HSTRING::from(url));
            }
        }
    }

    pub fn close(&self) {
        teardown(&self.state);
    }
}

fn start_environment(host: &Rc<HostInner>) {
    let completed = host.clone();
    let handler = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(
        move |code, environment| {
            environment_ready(&completed, code.ok().and(environment));
            Ok(())
        },
    ));
    let folder = HSTRING::from(host.user_data_folder.as_os_str());
    let options = environment_options(host.os_sso);
    let started = unsafe {
        CreateCoreWebView2EnvironmentWithOptions(PCWSTR::null(), &folder, &options, &handler)
    };
    if started.is_err() {
        environment_ready(host, None);
    }
}

fn environment_ready(host: &Rc<HostInner>, environment: Option<ICoreWebView2Environment>) {
    let next = match &environment {
        Some(environment) => Environment::Ready(environment.clone()),
        None => Environment::Idle,
    };
    let Environment::Creating(waiting) = host.environment.replace(next) else {
        return;
    };
    for embed in waiting {
        match &environment {
            Some(environment) => create_controller(environment, &embed),
            None => fail(&embed),
        }
    }
}

fn create_controller(environment: &ICoreWebView2Environment, embed: &SharedEmbed) {
    let container = embed.borrow().container;
    let target = embed.clone();
    let host_environment = environment.clone();
    let handler =
        CreateCoreWebView2ControllerCompletedHandler::create(Box::new(move |code, controller| {
            let attached = code
                .and_then(|()| controller.ok_or_else(|| windows::core::Error::from(HRESULT(-1))))
                .and_then(|controller| {
                    attach(&target, controller.clone(), &host_environment).inspect_err(|_| unsafe {
                        let _ = controller.Close();
                    })
                });
            if attached.is_err() {
                fail(&target);
            }
            Ok(())
        }));
    if unsafe { environment.CreateCoreWebView2Controller(container, &handler) }.is_err() {
        fail(embed);
    }
}

fn attach(
    embed: &SharedEmbed,
    controller: ICoreWebView2Controller,
    environment: &ICoreWebView2Environment,
) -> windows::core::Result<()> {
    let (spec, events, closed) = {
        let state = embed.borrow();
        (state.spec.clone(), state.events.clone(), state.closed)
    };
    if closed {
        unsafe { controller.Close() }?;
        return Ok(());
    }
    let webview = unsafe { controller.CoreWebView2() }?;
    unsafe {
        controller
            .cast::<ICoreWebView2Controller2>()?
            .SetDefaultBackgroundColor(COREWEBVIEW2_COLOR {
                A: 255,
                R: (spec.background >> 16) as u8,
                G: (spec.background >> 8) as u8,
                B: spec.background as u8,
            })?;
        webview.Settings()?.SetIsStatusBarEnabled(false)?;
    }
    let html = embed.borrow_mut().app_html.take();
    let account = if let Some(AppDocument::LoopComponent { account }) = &html {
        Some(account.clone()).filter(|s| !s.is_empty())
    } else {
        None
    };
    restrict_navigation(&webview, &spec.url, account)?;
    block_app_launch(&webview)?;
    watch_source(&webview, events.clone())?;
    watch_loaded(&webview, events.clone())?;
    if matches!(
        &html,
        Some(AppDocument::Teams { .. } | AppDocument::Local { .. })
    ) {
        guard_tab_popups(&webview, events.clone())?;
    }
    if let Some(AppDocument::Teams { content_url }) = html {
        let script = include_str!("teams_tab.js").replace(
            "__TAB_URL__",
            &serde_json::Value::String(content_url).to_string(),
        );
        let done = webview2_com::AddScriptToExecuteOnDocumentCreatedCompletedHandler::create(
            Box::new(|_, _| Ok(())),
        );
        unsafe {
            webview.AddScriptToExecuteOnDocumentCreated(&HSTRING::from(script), &done)?;
        }
        crate::host_dialog::on_host_message(
            &webview,
            |origin| origin.starts_with("https://teams.cloud.microsoft/v2/"),
            move |_, message| {
                if message == "tab-unavailable" {
                    let _ = events.send(EmbedEvent::TabFailed);
                }
            },
        )?;
    } else if let Some(AppDocument::Local { html, reply }) = html {
        crate::host_dialog::serve_host_page(&webview, environment, &spec.url, &html)?;
        let page = spec.url.clone();
        crate::host_dialog::on_host_message(
            &webview,
            move |origin| origin == page,
            move |view, raw| {
                if serde_json::from_str::<serde_json::Value>(&raw).is_ok_and(|v| {
                    v["kind"] == "sdk"
                        && v.get("dialogId").is_none()
                        && v["message"]["func"] == "appInitialization.failure"
                }) {
                    let _ = events.send(EmbedEvent::TabFailed);
                    return;
                }
                for reply in reply(&raw) {
                    if let Ok(directive) = serde_json::from_str::<serde_json::Value>(&reply)
                        && let Some(url) = directive["url"].as_str()
                    {
                        match directive["kind"].as_str() {
                            Some("openTab") => {
                                if let Some(url) = app_base::open_link::teams_app_url(url) {
                                    let _ = events.send(EmbedEvent::NewWindow(url));
                                }
                                continue;
                            }
                            Some("openExternal") => {
                                if let Some(url) = app_base::task_dialog::tab::external_url(url) {
                                    let _ = events.send(EmbedEvent::ExternalLink(url));
                                }
                                continue;
                            }
                            _ => {}
                        }
                    }
                    unsafe {
                        let _ = view.PostWebMessageAsJson(&HSTRING::from(reply));
                    }
                }
            },
        )?;
    } else {
        forward_new_windows(&webview, events)?;
    }
    embed.borrow_mut().view = Some(EmbedView {
        controller,
        webview: webview.clone(),
    });
    layout(embed);
    unsafe { webview.Navigate(&HSTRING::from(spec.url.as_str())) }
}

fn fail(embed: &SharedEmbed) {
    let events = embed.borrow().events.clone();
    if teardown(embed) {
        let _ = events.send(EmbedEvent::Closed);
    }
}

fn teardown(embed: &SharedEmbed) -> bool {
    let (controller, container) = {
        let mut state = embed.borrow_mut();
        if state.closed {
            return false;
        }
        state.closed = true;
        (
            state.view.take().map(|view| view.controller),
            state.container,
        )
    };
    unsafe {
        if let Some(controller) = controller {
            let _ = controller.Close();
        }
        let _ = DestroyWindow(container);
    }
    true
}

fn layout(embed: &SharedEmbed) {
    let (owner, container, bounds, visible, cutouts, controller) = {
        let state = embed.borrow();
        if state.closed {
            return;
        }
        (
            HWND(state.spec.parent as *mut _),
            state.container,
            state.bounds,
            state.visible,
            state.cutouts.clone(),
            state.view.as_ref().map(|view| view.controller.clone()),
        )
    };
    let Some(bounds) = bounds else {
        return;
    };
    let shown = visible && bounds.has_area();
    let mut origin = POINT {
        x: bounds.x,
        y: bounds.y,
    };
    unsafe {
        let _ = ClientToScreen(owner, &mut origin);
        let _ = SetWindowPos(
            container,
            None,
            origin.x,
            origin.y,
            bounds.width,
            bounds.height,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
        apply_region(container, bounds, &cutouts);
        let _ = ShowWindow(container, if shown { SW_SHOWNA } else { SW_HIDE });
        if let Some(controller) = controller {
            let _ = controller.SetBounds(RECT {
                left: 0,
                top: 0,
                right: bounds.width,
                bottom: bounds.height,
            });
            let _ = controller.SetIsVisible(shown);
        }
    }
}

unsafe fn apply_region(container: HWND, content: EmbedBounds, cutouts: &[EmbedBounds]) {
    let local = local_cutouts(content, cutouts);
    if local.is_empty() {
        unsafe { SetWindowRgn(container, None, true) };
        return;
    }
    unsafe {
        let region = CreateRectRgn(0, 0, content.width, content.height);
        for cutout in local {
            let hole = CreateRectRgn(
                cutout.x,
                cutout.y,
                cutout.x + cutout.width,
                cutout.y + cutout.height,
            );
            CombineRgn(Some(region), Some(region), Some(hole), RGN_DIFF);
            let _ = DeleteObject(HGDIOBJ(hole.0));
        }
        SetWindowRgn(container, Some(region), true);
    }
}

fn follow_owner(owner: HWND) {
    unsafe {
        let _ = SetWindowSubclass(owner, Some(owner_procedure), OWNER_SUBCLASS_ID, 0);
    }
}

extern "system" fn owner_procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _subclass: usize,
    _data: usize,
) -> LRESULT {
    if message == WM_WINDOWPOSCHANGED {
        let moved: Vec<SharedEmbed> = OPEN_EMBEDS.with(|embeds| {
            embeds
                .borrow()
                .iter()
                .filter_map(Weak::upgrade)
                .filter(|embed| {
                    embed
                        .try_borrow()
                        .is_ok_and(|state| state.spec.parent == window.0 as isize)
                })
                .collect()
        });
        for embed in &moved {
            layout(embed);
        }
    }
    unsafe { DefSubclassProc(window, message, wparam, lparam) }
}

fn create_container(owner: HWND) -> windows::core::Result<HWND> {
    let instance = HINSTANCE(unsafe { GetModuleHandleW(None) }?.0);
    REGISTER_CONTAINER_CLASS.call_once(|| {
        let class = WNDCLASSW {
            lpfnWndProc: Some(container_procedure),
            hInstance: instance,
            lpszClassName: CONTAINER_CLASS,
            ..Default::default()
        };
        unsafe { RegisterClassW(&class) };
    });
    unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            CONTAINER_CLASS,
            w!(""),
            WS_POPUP | WS_CLIPCHILDREN,
            0,
            0,
            0,
            0,
            Some(owner),
            None,
            Some(instance),
            None,
        )
    }
}

extern "system" fn container_procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

fn watch_source(
    webview: &ICoreWebView2,
    events: UnboundedSender<EmbedEvent>,
) -> windows::core::Result<()> {
    let handler = SourceChangedEventHandler::create(Box::new(move |sender, _| {
        if let Some(sender) = sender {
            let mut source = PWSTR::null();
            if unsafe { sender.Source(&mut source) }.is_ok() {
                let _ = events.send(EmbedEvent::Navigated(take_pwstr(source)));
            }
        }
        Ok(())
    }));
    let mut token = 0;
    unsafe { webview.add_SourceChanged(&handler, &mut token) }
}

// The Office launcher can redirect to a product home without forwarding
// the account hint. Carry it once, only to the matching first-party home.
fn office_handoff(initial: &str, destination: &str) -> Option<String> {
    use session::trusted_url::trusted_https_url;
    let start = trusted_https_url(initial, &MICROSOFT_HOSTS)?;
    let slug = start.path().strip_prefix("/launch/")?;
    if start.host_str()? != "m365.cloud.microsoft"
        || slug.is_empty()
        || !slug.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return None;
    }
    let mut dest = trusted_https_url(destination, &MICROSOFT_HOSTS)?;
    if dest.host_str()? != format!("{slug}.cloud.microsoft")
        || dest.path() != "/"
        || dest.query_pairs().any(|(key, _)| key == "login_hint")
    {
        return None;
    }
    let (_, hint) = start
        .query_pairs()
        .find(|(key, value)| key == "login_hint" && !value.is_empty())?;
    if !dest.query_pairs().any(|(key, _)| key == "auth") {
        dest.query_pairs_mut().append_pair("auth", "2");
    }
    dest.query_pairs_mut().append_pair("login_hint", &hint);
    Some(dest.to_string())
}

fn restrict_navigation(
    webview: &ICoreWebView2,
    initial: &str,
    mut account: Option<String>,
) -> windows::core::Result<()> {
    let mut initial = Some(initial.to_owned());
    let handler = NavigationStartingEventHandler::create(Box::new(move |view, arguments| {
        let Some(arguments) = arguments else {
            return Ok(());
        };
        let mut target = PWSTR::null();
        unsafe { arguments.Uri(&mut target) }?;
        let dest = take_pwstr(target);
        if !is_trusted_https_url(&dest, &MICROSOFT_HOSTS) {
            unsafe { arguments.SetCancel(true) }?;
        } else if let Some(hint) = account.as_deref()
            && let Some(mut url) = session::trusted_url::trusted_https_url(&dest, &MICROSOFT_HOSTS)
            && url.host_str() == Some("login.microsoftonline.com")
            && url.path().ends_with("/authorize")
            && url
                .query_pairs()
                .any(|(k, v)| k == "redirect_uri" && v.starts_with("https://loop.cloud.microsoft/"))
            && url
                .query_pairs()
                .filter(|(k, _)| k == "prompt")
                .map(|(_, v)| v)
                .eq(["select_account"])
            && !url.query_pairs().any(|(k, _)| k == "login_hint")
            && let Some(view) = view.as_ref()
        {
            // With an active work identity, ask Entra to use that account.
            // Keep all other prompts and let Entra enforce interactive auth.
            let pairs: Vec<_> = url
                .query_pairs()
                .filter(|(k, _)| k != "prompt")
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect();
            url.query_pairs_mut()
                .clear()
                .extend_pairs(pairs)
                .append_pair("login_hint", hint);
            account = None;
            unsafe {
                arguments.SetCancel(true)?;
                view.Navigate(&HSTRING::from(url.as_str()))?;
            }
        } else if let Some(start) = initial.as_deref()
            && dest != start
            && let Some(view) = view
        {
            let next = office_handoff(start, &dest);
            initial = None;
            if let Some(next) = next {
                unsafe {
                    arguments.SetCancel(true)?;
                    view.Navigate(&HSTRING::from(next))?;
                }
            }
        }
        Ok(())
    }));
    let mut token = 0;
    unsafe { webview.add_NavigationStarting(&handler, &mut token) }
}

fn watch_loaded(
    webview: &ICoreWebView2,
    events: UnboundedSender<EmbedEvent>,
) -> windows::core::Result<()> {
    let handler = NavigationCompletedEventHandler::create(Box::new(move |_, _| {
        let _ = events.send(EmbedEvent::Loaded);
        Ok(())
    }));
    let mut token = 0;
    unsafe { webview.add_NavigationCompleted(&handler, &mut token) }
}

// A sign-in popup must keep its opener and the WebView cookie store. Let
// WebView2 create it, but never hand an arbitrary protocol to Windows.
fn allow_tab_popup(target: &str) -> bool {
    target == "about:blank"
        || app_base::task_dialog::tab::external_url(target)
            .is_some_and(|url| url.starts_with("https://"))
}

fn guard_tab_popups(
    webview: &ICoreWebView2,
    events: UnboundedSender<EmbedEvent>,
) -> windows::core::Result<()> {
    let handler = NewWindowRequestedEventHandler::create(Box::new(move |_, arguments| {
        let Some(arguments) = arguments else {
            return Ok(());
        };
        let mut target = PWSTR::null();
        unsafe { arguments.Uri(&mut target)? };
        let target = take_pwstr(target);
        if allow_tab_popup(&target) {
            return Ok(());
        }
        unsafe { arguments.SetHandled(true)? };
        if let Some(url) = app_base::open_link::teams_app_url(&target) {
            let mut initiated = BOOL::default();
            unsafe { arguments.IsUserInitiated(&mut initiated)? };
            if initiated.as_bool() {
                let _ = events.send(EmbedEvent::NewWindow(url));
            }
        }
        Ok(())
    }));
    let mut token = 0;
    unsafe { webview.add_NewWindowRequested(&handler, &mut token) }
}

fn forward_new_windows(
    webview: &ICoreWebView2,
    events: UnboundedSender<EmbedEvent>,
) -> windows::core::Result<()> {
    let handler = NewWindowRequestedEventHandler::create(Box::new(move |_, arguments| {
        let Some(arguments) = arguments else {
            return Ok(());
        };
        let mut target = PWSTR::null();
        let mut user_initiated = BOOL::default();
        unsafe {
            arguments.Uri(&mut target)?;
            arguments.IsUserInitiated(&mut user_initiated)?;
            arguments.SetHandled(true)?;
        }
        let target = take_pwstr(target);
        if user_initiated.as_bool() {
            let _ = events.send(EmbedEvent::NewWindow(target));
        }
        Ok(())
    }));
    let mut token = 0;
    unsafe { webview.add_NewWindowRequested(&handler, &mut token) }
}

#[cfg(test)]
mod handoff_tests {
    use super::{allow_tab_popup, office_handoff};

    #[test]
    fn tab_popups_keep_web_sign_in_and_reject_non_web_dispatch() {
        assert!(allow_tab_popup("about:blank"));
        assert!(allow_tab_popup(
            "https://login.example.org/oauth?prompt=select_account"
        ));
        for target in [
            "file:///tmp/demo",
            "custom:open",
            "javascript:void(0)",
            "https://user@example.org/",
            "http://example.org",
            "https://teams.microsoft.com/l/entity/demo/home",
        ] {
            assert!(!allow_tab_popup(target), "{target}");
        }
    }

    #[test]
    fn account_follows_only_the_corresponding_product_home() {
        let start =
            "https://m365.cloud.microsoft/launch/sample?auth=2&login_hint=user%40example.invalid";
        assert_eq!(
            office_handoff(start, "https://sample.cloud.microsoft/").unwrap(),
            "https://sample.cloud.microsoft/?auth=2&login_hint=user%40example.invalid"
        );
        for dest in [
            "https://sample.cloud.microsoft/path",
            "https://other.cloud.microsoft/",
            "https://sample.cloud.microsoft.example/",
            "https://sample.cloud.microsoft/?login_hint=other",
        ] {
            assert!(office_handoff(start, dest).is_none());
        }
    }
}
