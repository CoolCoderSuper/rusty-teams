//! The shared whiteboard on the stage of the call window, as Teams shows it: the board's own page,
//! ready to draw on.

use app_ui_kit::spoken::read_news;
use app_viewers::views::web_board::{WebBoard, WebBoardEvent};
use gpui_kit::component::button::Button;
use gpui_kit::component::v_flex;
use gpui_kit::*;
use state::call::board::{SharedBoard, shared_board_page};

use crate::app_state::AppState;
use crate::i18n::{tr, tr_with};
use crate::theme;

const STAGE_RADIUS: f32 = 12.;

pub struct BoardView {
    app: Entity<AppState>,
    session_id: String,
    is_own: bool,
    is_app: bool,
    is_deck: bool,
    /// The address that the page has, with what belongs to it.
    told: (String, Option<String>),
    takes_changes: bool,
    /// The stage offers the browser instead.
    failed: bool,
    page: Entity<WebBoard>,
    _events: Subscription,
}

impl BoardView {
    pub fn new(
        app: Entity<AppState>,
        board: SharedBoard,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let state = app.read(cx);
        let engine = state.engine.clone();
        let session = state.session_for_slides();
        let meeting = state.meeting_for_apps(&board.thread_id);
        let session_id = board.session_id.clone();
        let (is_own, is_app, is_deck) = (board.is_own, board.is_app(), board.is_deck());
        let told = (board.url.clone(), board.pass_through.clone());
        let page = async move { shared_board_page(engine?, session, &board, meeting).await };
        let page = cx.new(|cx| WebBoard::new(app.clone(), page, window, cx));
        let events = cx.subscribe(&page, Self::on_event);
        BoardView {
            app,
            session_id,
            is_own,
            is_app,
            is_deck,
            told,
            takes_changes: false,
            failed: false,
            page,
            _events: events,
        }
    }

    pub fn shows(&self, board: &SharedBoard) -> bool {
        self.session_id == board.session_id
    }

    pub fn failed(&self) -> bool {
        self.failed
    }

    pub fn hide(&self, window: &Window, cx: &App) {
        self.page.read(cx).hide(window);
    }

    fn on_event(&mut self, _: Entity<WebBoard>, event: &WebBoardEvent, cx: &mut Context<Self>) {
        match event {
            WebBoardEvent::Ready => {
                self.takes_changes = true;
                self.follow(cx);
            }
            WebBoardEvent::Address { url, pass_through } => {
                if self.is_own && !self.is_app {
                    let (url, data) = (url.clone(), pass_through.clone());
                    (self.app).update(cx, |state, _| state.change_board_address(url, data));
                }
            }
            WebBoardEvent::Setup(_) => {}
            WebBoardEvent::Picture(picture) if self.is_own && self.is_deck => {
                let picture = picture.clone();
                (self.app).update(cx, |state, _| {
                    state.deck_is_ready(&self.session_id, picture)
                });
            }
            WebBoardEvent::Picture(_) => {}
            WebBoardEvent::Failed => {
                self.failed = true;
                cx.notify();
                if self.is_own && self.is_deck {
                    (self.app).update(cx, |state, cx| state.deck_failed(&self.session_id, cx));
                } else if self.is_own {
                    (self.app).update(cx, |state, cx| state.stop_call_share(cx));
                }
            }
        }
    }

    /// Whoever shares the board makes its file first, so its address changes while it is shared.
    pub fn follow(&mut self, cx: &mut Context<Self>) {
        let Some(board) = self.app.read(cx).shared_board() else {
            return;
        };
        if !self.takes_changes || !self.shows(&board) {
            return;
        }
        let now = (board.url, board.pass_through);
        if now != self.told && self.page.read(cx).change_address(&now.0, now.1.as_deref()) {
            self.told = now;
        }
    }
}

impl Render for BoardView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let upload = self.app.read(cx).deck_upload(&self.session_id);
        let cancel = Button::new("call-deck-upload-cancel")
            .label(tr("common.cancel"))
            .on_click(cx.listener(|board, _, _, cx| {
                (board.app).update(cx, |state, cx| state.cancel_deck_upload(cx));
            }));
        div()
            .id("call-board")
            .debug_selector(|| "call-board".into())
            .flex_1()
            .min_w_0()
            .h_full()
            .rounded(px(STAGE_RADIUS))
            .overflow_hidden()
            .relative()
            .child(self.page.clone())
            .children(
                upload.map(|(name, percent)| upload_words(name, percent).child(cancel.mt(px(8.)))),
            )
    }
}

/// Below the spinner of the page.
fn upload_words(name: String, percent: u8) -> Div {
    let words = tr_with(
        "attachments.uploading",
        &[("percent", &percent.to_string())],
    );
    v_flex()
        .absolute()
        .left_0()
        .right_0()
        .top(relative(0.5))
        .pt(px(32.))
        .px(px(16.))
        .gap(px(4.))
        .items_center()
        .text_size(theme::text_body())
        .child(div().max_w_full().truncate().child(name))
        .child(
            read_news("call-deck-upload", words)
                .text_size(theme::text_label())
                .text_color(theme::text_muted()),
        )
}
