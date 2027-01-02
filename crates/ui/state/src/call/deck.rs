//! A PowerPoint file of the user for everybody in the meeting: PowerPoint Live.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use app_base::task_dialog::deck_page::{DeckPage, SCRIPT, Together};
use app_base::task_dialog::sdk::{DeckPicture, HostContext, slides_token};
use app_base::ui_locale::tr;
use calling::notices::DECK_SHARE_FAILED_NOTICE;
use calling::{CallCommand, CallUpdate, DeckSnapshot, SharedDeck, StageDeck};
use chatsvc::endpoints::SLIDES_RESOURCE;
use gpui_kit::{Context, Task};
pub use graph::CloudFile;
use graph::Deck;
use serde_json::Value;
use session::{App, Scope, Session};
pub use teams_core::FileKind;
use tokio::sync::{mpsc, watch};
use tokio::task::AbortHandle;

use crate::app_state::AppState;
use crate::backend::Engine;
use crate::call::board::{BoardPage, SharedBoard};
use crate::runtime;
use crate::task_dialog::fetch_identity;

/// PowerPoint Live takes no larger file.
const MAX_BYTES: u64 = 2048 * 1024 * 1024;

#[derive(Default)]
pub struct Decks {
    /// PowerPoint files that the user opened last, newest first.
    pub recent: Vec<CloudFile>,
    pub loading: Option<Task<()>>,
    pub(super) shown: Option<Arc<OwnDeck>>,
    /// Teams was asked to share `shown`.
    is_told: bool,
    /// Teams shares `shown` with everybody.
    is_shared: bool,
}

/// The deck on our own stage. The others see it once PowerPoint has made its picture.
#[derive(Debug)]
pub struct OwnDeck {
    call_id: u64,
    /// Empty while a file from this computer is on its way to OneDrive.
    file: watch::Receiver<Option<CloudFile>>,
    upload: Option<Upload>,
    /// New for each share, also of the same file.
    content_id: String,
    /// The session of somebody else that was on the stage before.
    replaces: Option<String>,
    details: OnceLock<Deck>,
}

#[derive(Debug)]
struct Upload {
    name: String,
    percent: watch::Receiver<u8>,
    running: AbortHandle,
}

impl OwnDeck {
    fn file(&self) -> Option<CloudFile> {
        self.file.borrow().clone()
    }

    /// `None` when the upload failed.
    async fn uploaded(&self) -> Option<CloudFile> {
        let mut file = self.file.clone();
        let uploaded = file.wait_for(Option::is_some).await.ok()?.clone();
        uploaded
    }
}

impl PartialEq for OwnDeck {
    fn eq(&self, other: &Self) -> bool {
        self.content_id == other.content_id
    }
}

impl Eq for OwnDeck {}

/// A deck for the stage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum DeckSource {
    Own(Arc<OwnDeck>),
    Shared(Box<SharedDeck>),
}

fn can_be_shared(file: &CloudFile) -> bool {
    FileKind::from_name(&file.name) == FileKind::PowerPoint
        && file.drive_id.is_some()
        && file.item_id.is_some()
}

/// A channel meeting has its files in the channel, every other one in the chat files of the user.
async fn upload_deck(
    engine: &Engine,
    thread_id: &str,
    path: &Path,
    progress: impl Fn(u8) + Send + Sync,
) -> teams_core::Result<Option<CloudFile>> {
    let Some(name) = path.file_name().map(|name| name.to_string_lossy()) else {
        return Ok(None);
    };
    let size = tokio::fs::metadata(path).await.map_or(0, |file| file.len());
    if size == 0 || size > MAX_BYTES {
        return Ok(None);
    }
    let Ok(bytes) = tokio::fs::read(path).await else {
        return Ok(None);
    };
    let uploaded = engine
        .upload_attachment_file(thread_id, &name, &bytes, progress)
        .await?;
    if uploaded.home_drive {
        // The meeting's organization cannot read it there.
        engine.discard_attachment(&uploaded).await?;
        return Ok(None);
    }
    Ok(Some(CloudFile {
        name: uploaded.name,
        size,
        web_url: uploaded.web_url,
        drive_id: Some(uploaded.drive_id),
        item_id: Some(uploaded.item_id),
        last_opened: None,
    }))
}

fn demo_decks() -> Vec<CloudFile> {
    let names = ["Q4 planning.pptx", "Release 42.pptx"];
    names
        .map(|name| CloudFile {
            name: name.into(),
            size: 20_000,
            web_url: format!("https://example.com/demo/{name}"),
            drive_id: Some("demo-drive".into()),
            item_id: Some(name.into()),
            last_opened: None,
        })
        .into()
}

impl AppState {
    pub fn can_share_deck(&self) -> bool {
        self.web_pages.is_some()
            && (self.call.as_ref())
                .is_some_and(|call| call.meeting_target.is_some() && call.model.can_share_app())
    }

    /// When the menu opens, as a file may have been opened since.
    pub fn look_for_decks(&mut self, cx: &mut Context<Self>) {
        if !self.can_share_deck() || self.decks.loading.is_some() {
            return;
        }
        if self.mode.demo {
            self.decks.recent = demo_decks();
            return;
        }
        let Some(engine) = self.engine.clone() else {
            return;
        };
        let asking = runtime::spawn(async move { engine.recent_cloud_files().await });
        self.decks.loading = Some(cx.spawn(async move |this, cx| {
            let files = asking.await;
            this.update(cx, |state, cx| {
                state.decks.loading = None;
                if let Ok(Ok(files)) = files {
                    state.decks.recent = files.into_iter().filter(can_be_shared).collect();
                }
                cx.notify();
            })
            .ok();
        }));
    }

    pub fn share_deck(&mut self, file: CloudFile, cx: &mut Context<Self>) {
        if can_be_shared(&file) {
            self.show_own_deck(watch::channel(Some(file)).1, None, cx);
        }
    }

    /// Uploads a file from this computer first.
    pub fn share_local_deck(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let name = path.file_name().map(|name| name.to_string_lossy());
        let name = name.unwrap_or_default().into_owned();
        let thread_id = (self.call.as_ref())
            .and_then(|call| Some(call.meeting_target.as_ref()?.thread_id.clone()));
        let access = self.engine.clone().zip(thread_id);
        let is_deck = FileKind::from_name(&name) == FileKind::PowerPoint;
        let Some((engine, thread_id)) = access.filter(|_| is_deck) else {
            self.set_call_share_menu(false, cx);
            self.raise_notice(tr(DECK_SHARE_FAILED_NOTICE), None, cx);
            return;
        };
        let (arrived, file) = watch::channel(None);
        let (told, percent) = watch::channel(0);
        let (moved, mut moves) = mpsc::unbounded_channel();
        let (_, running) = runtime::spawn_abortable(async move {
            let progress = move |now: u8| {
                told.send_replace(now);
                let _ = moved.send(());
            };
            match upload_deck(&engine, &thread_id, &path, progress).await {
                Ok(file) => {
                    arrived.send_replace(file);
                }
                Err(error) => log::warn!("the upload of a deck failed: {error}"),
            }
        });
        let upload = Upload {
            name,
            percent,
            running: running.clone(),
        };
        self.show_own_deck(file, Some(upload), cx);
        let content_id = self.own_deck().map(|deck| deck.content_id.clone());
        cx.spawn(async move |this, cx| {
            while moves.recv().await.is_some() {
                let goes_on = this.update(cx, |state, cx| {
                    cx.notify();
                    (content_id.as_deref()).is_some_and(|id| state.deck_upload(id).is_some())
                });
                if !goes_on.unwrap_or(false) {
                    running.abort();
                }
            }
            this.update(cx, |_, cx| cx.notify()).ok();
        })
        .detach();
    }

    /// The name of the file that is still on its way to OneDrive, with the percent that are there.
    pub fn deck_upload(&self, content_id: &str) -> Option<(String, u8)> {
        let deck = self.own_deck()?;
        let upload = deck.upload.as_ref()?;
        let waits = deck.content_id == content_id && deck.file.borrow().is_none();
        waits.then(|| (upload.name.clone(), *upload.percent.borrow()))
    }

    /// What was shared before the upload goes on.
    pub fn cancel_deck_upload(&mut self, cx: &mut Context<Self>) {
        self.drop_waiting_deck();
        cx.notify();
    }

    fn show_own_deck(
        &mut self,
        file: watch::Receiver<Option<CloudFile>>,
        upload: Option<Upload>,
        cx: &mut Context<Self>,
    ) {
        self.set_call_share_menu(false, cx);
        let Some(call) = self.call.as_ref().filter(|_| self.can_share_deck()) else {
            return;
        };
        self.decks.shown = Some(Arc::new(OwnDeck {
            call_id: call.id,
            file,
            upload,
            content_id: uuid::Uuid::new_v4().to_string(),
            replaces: (call.model.whiteboard.as_ref()).map(|share| share.session_id.clone()),
            details: OnceLock::new(),
        }));
        self.decks.is_told = false;
        self.decks.is_shared = false;
        cx.notify();
    }

    fn own_deck(&self) -> Option<&Arc<OwnDeck>> {
        let call_id = self.call.as_ref()?.id;
        (self.decks.shown.as_ref()).filter(|deck| deck.call_id == call_id)
    }

    /// The own deck for the stage, also while it gets ready. What somebody else shares after it
    /// stands there instead.
    pub(super) fn deck_on_stage(&self) -> Option<SharedBoard> {
        let call = self.call.as_ref()?;
        let deck = self.own_deck()?;
        let other = call.model.whiteboard.as_ref();
        if other.is_some_and(|share| deck.replaces.as_ref() != Some(&share.session_id)) {
            return None;
        }
        Some(SharedBoard {
            session_id: deck.content_id.clone(),
            url: deck.file().map(|file| file.web_url).unwrap_or_default(),
            pass_through: None,
            app_id: None,
            is_own: true,
            thread_id: call.meeting_target.as_ref()?.thread_id.clone(),
            meeting_tenant_id: None,
            deck: Some(DeckSource::Own(deck.clone())),
            call_id: call.model.call_id.clone(),
        })
    }

    pub fn session_for_slides(&self) -> Option<Arc<Session>> {
        self.live_session.clone()
    }

    /// For the page of a deck that is on the stage now.
    pub fn answer_slides_token(&self, id: u64, renew: bool, cx: &mut Context<Self>) -> Task<Value> {
        let shown = self.shared_board().is_some_and(|board| board.is_deck());
        let Some(session) = self.live_session.clone().filter(|_| shown) else {
            return Task::ready(slides_token(id, None));
        };
        let asking = runtime::spawn(async move {
            let scope = Scope::new(SLIDES_RESOURCE, ".default");
            session.access_token(App::Teams, &scope, renew).await
        });
        cx.background_executor().spawn(async move {
            let token = asking.await.ok().and_then(Result::ok);
            if token.is_none() {
                log::warn!("no sign-in for the slides of a deck");
            }
            slides_token(id, token.as_deref())
        })
    }

    /// The page has its picture of the deck, with which the others can open it.
    pub fn deck_is_ready(&mut self, content_id: &str, picture: DeckPicture) {
        let Some(deck) = self.own_deck().filter(|deck| deck.content_id == content_id) else {
            return;
        };
        // The page can be made anew while the deck is shared.
        let Some(details) = deck.details.get().filter(|_| !self.decks.is_told) else {
            return;
        };
        let Some(file) = deck.file() else {
            return;
        };
        let deck = stage_deck(deck, file, details, picture);
        self.decks.is_told = true;
        self.send_call_command(CallCommand::ShareDeck(Box::new(deck)));
    }

    /// The page could not draw it.
    pub fn deck_failed(&mut self, content_id: &str, cx: &mut Context<Self>) {
        if self
            .own_deck()
            .is_none_or(|deck| deck.content_id != content_id)
        {
            return;
        }
        let before = (self.call.as_ref()).and_then(|call| call.model.own_board.as_ref());
        let goes_on = before.is_some_and(|share| share.whiteboard || share.app_id.is_some());
        if goes_on && !self.decks.is_told {
            self.drop_waiting_deck();
        } else {
            self.end_own_deck(cx);
        }
        self.raise_notice(tr(DECK_SHARE_FAILED_NOTICE), None, cx);
    }

    /// Something else gets shared, so a deck that still gets ready must not replace it later.
    pub(super) fn drop_waiting_deck(&mut self) {
        if !self.decks.is_told {
            self.forget_own_deck();
        }
    }

    /// Whether a deck was there to end.
    pub(super) fn end_own_deck(&mut self, cx: &mut Context<Self>) -> bool {
        // The share of an earlier call ended with it.
        let was_shown = self.own_deck().is_some();
        let before = (self.call.as_ref()).is_some_and(|call| call.model.own_board.is_some());
        if was_shown && (self.decks.is_told || before) {
            self.send_call_command(CallCommand::StopBoard);
        }
        self.forget_own_deck();
        cx.notify();
        was_shown
    }

    fn forget_own_deck(&mut self) {
        let shown = self.decks.shown.take();
        if let Some(upload) = shown.as_ref().and_then(|deck| deck.upload.as_ref()) {
            upload.running.abort();
        }
        self.decks.is_told = false;
        self.decks.is_shared = false;
    }

    /// What was shared before this deck can still start and end while this one gets ready.
    pub(super) fn follow_own_deck(&mut self, call_id: u64, update: &CallUpdate) {
        let Some(deck) = self.own_deck().filter(|deck| deck.call_id == call_id) else {
            return;
        };
        let is_shared = self.decks.is_shared;
        match update {
            CallUpdate::OwnBoard(Some(share)) if self.decks.is_told => {
                if share.url.is_some() && share.url == deck.file().map(|file| file.web_url) {
                    self.decks.is_shared = true;
                } else if is_shared {
                    self.forget_own_deck();
                }
            }
            CallUpdate::OwnBoard(None) if is_shared => self.forget_own_deck(),
            CallUpdate::DeckNotShared(id) if *id == deck.content_id => self.forget_own_deck(),
            _ => {}
        }
    }
}

fn stage_deck(own: &OwnDeck, file: CloudFile, deck: &Deck, picture: DeckPicture) -> StageDeck {
    StageDeck {
        share_id: own.content_id.clone(),
        item_id: file.item_id.unwrap_or_default(),
        name: deck.name.clone(),
        web_url: file.web_url,
        web_dav_url: deck.web_dav_url.clone(),
        download_url: deck.download_url.clone(),
        size: deck.size,
        etag: deck.etag.clone(),
        site_id: deck.site_id.clone(),
        unique_id: deck.unique_id.clone(),
        font_catalog_url: deck.font_catalog_url.clone(),
        viewer_url: deck.viewer_url.clone(),
        script_url: SCRIPT.to_owned(),
        snapshot: DeckSnapshot {
            session_id: picture.session_id,
            url: picture.url,
            regional_url: picture.regional_url,
        },
    }
}

/// What the page draws, from the file of the user or from what somebody else shares.
struct Drawn {
    name: String,
    size: u64,
    etag: String,
    download_url: String,
    viewer_url: String,
    font_catalog_url: Option<String>,
    item_id: String,
    picture_url: Option<String>,
}

async fn drawn(engine: &Engine, deck: &DeckSource) -> Option<Drawn> {
    let deck = match deck {
        DeckSource::Own(deck) => deck,
        DeckSource::Shared(deck) => {
            let deck = SharedDeck::clone(deck);
            return Some(Drawn {
                name: deck.name,
                size: deck.size,
                etag: deck.etag,
                download_url: deck.download_url,
                viewer_url: deck.viewer_url,
                font_catalog_url: deck.font_catalog_url,
                item_id: deck.item_id,
                picture_url: deck.picture_url,
            });
        }
    };
    let file = deck.uploaded().await?;
    let (drive_id, item_id) = (file.drive_id?, file.item_id?);
    let details = engine.deck(&drive_id, &item_id).await;
    let details = details
        .inspect_err(|_| log::warn!("the deck could not be read"))
        .ok()?;
    // Another window of the same share has the same file.
    let details = deck.details.get_or_init(|| details);
    Some(Drawn {
        name: details.name.clone(),
        size: details.size,
        etag: details.etag.clone(),
        download_url: details.download_url.clone(),
        viewer_url: details.viewer_url.clone(),
        font_catalog_url: details.font_catalog_url.clone(),
        item_id,
        picture_url: None,
    })
}

pub(super) async fn deck_page(
    engine: Arc<Engine>,
    session: Option<Arc<Session>>,
    board: &SharedBoard,
) -> Option<BoardPage> {
    let deck = drawn(&engine, board.deck.as_ref()?).await?;
    let background = crate::theme::background_hex();
    let identity = fetch_identity(Some(engine)).await;
    let user_mri = format!("8:orgid:{}", identity.user_id);
    let service_url = match &session {
        Some(session) => chatsvc::endpoints::resolve(session).await.slides,
        None => None,
    };
    let call_id =
        (board.call_id.as_deref()).filter(|_| session.is_some() && !identity.user_id.is_empty());
    let html = DeckPage {
        name: &deck.name,
        size: deck.size,
        etag: &deck.etag,
        download_url: &deck.download_url,
        viewer_url: &deck.viewer_url,
        font_catalog_url: deck.font_catalog_url.as_deref(),
        item_id: &deck.item_id,
        view_id: &uuid::Uuid::new_v4().to_string(),
        content_id: &board.session_id,
        presents: board.is_own,
        together: call_id.map(|call_id| Together {
            call_id,
            service_url: service_url.as_deref(),
            user_mri: &user_mri,
            tenant_id: &identity.tenant_id,
        }),
        picture: deck.picture_url.as_deref(),
        locale: &app_base::ui_locale::active_language(),
        background,
    }
    .html();
    Some(BoardPage {
        html,
        context: HostContext {
            user_id: identity.user_id,
            user_display_name: identity.display_name,
            tenant_id: identity.tenant_id,
            conversation_id: String::new(),
            // No app: the page gets no sign-in.
            app_id: String::new(),
            session_id: uuid::Uuid::new_v4().to_string(),
            dark: crate::theme::custom::is_dark(background),
            web_application_resource: None,
            page_host: None,
            tab: None,
            sub_entity_id: None,
            in_meeting: false,
            on_stage: false,
            meeting: Default::default(),
            live_share: false,
            may_go_on_stage: false,
            sets_up_tab: false,
        },
    })
}

#[cfg(test)]
mod tests {
    use calling::{CallCommand, CallUpdate, ContentShare, SharedDeck};
    use calling::{CallControl, MeetingTarget};
    use gpui_kit::{Context, Entity, TestAppContext};

    use super::{DeckPicture, Upload, demo_decks, runtime, upload_deck, watch};
    use crate::app_state::{AppState, WebViewProfile};
    use crate::call::actions::tests::{app_with_commands, live_meeting};

    fn meeting(cx: &mut TestAppContext) -> (Entity<AppState>, CallControl) {
        let (app, control) = app_with_commands(cx, live_meeting(true), None);
        app.update(cx, |state, _| {
            state.web_pages = Some(WebViewProfile {
                user_data_folder: Default::default(),
                os_sso: false,
            });
            state.call.as_mut().unwrap().meeting_target = Some(MeetingTarget {
                thread_id: "19:meeting_standup@thread.v2".into(),
                message_id: None,
                tenant_id: "tenant-1".into(),
                organizer_id: "ada".into(),
                meeting_data: None,
            });
        });
        (app, control)
    }

    fn picture() -> DeckPicture {
        DeckPicture {
            session_id: "snap".into(),
            url: "https://viewer.example/snap".into(),
            regional_url: None,
        }
    }

    fn read_file(state: &AppState) {
        let deck = state.own_deck().unwrap();
        let details = graph::Deck {
            name: deck.file().unwrap().name,
            size: 1,
            etag: String::new(),
            download_url: "https://files.example/deck".into(),
            viewer_url: "https://viewer.example/p/".into(),
            font_catalog_url: None,
            site_id: String::new(),
            unique_id: String::new(),
            web_dav_url: String::new(),
        };
        deck.details.set(details).unwrap();
    }

    /// Picks the first demo file and asks Teams to share it. Gives the id of the share.
    fn tell_deck(state: &mut AppState, cx: &mut Context<AppState>) -> String {
        state.share_deck(demo_decks().remove(0), cx);
        read_file(state);
        let id = state.deck_on_stage().unwrap().session_id;
        state.deck_is_ready(&id, picture());
        id
    }

    fn stops(control: &mut CallControl) -> bool {
        std::iter::from_fn(|| control.try_recv_command())
            .any(|command| command == CallCommand::StopBoard)
    }

    fn shared(url: &str) -> CallUpdate {
        CallUpdate::OwnBoard(Some(ContentShare {
            session_id: "session".into(),
            presenter: None,
            subject: String::new(),
            url: Some(url.to_owned()),
            whiteboard: false,
            app_id: None,
            pass_through: None,
            deck: None,
        }))
    }

    #[gpui_kit::test]
    fn a_deck_goes_to_the_others_once_powerpoint_has_its_picture(cx: &mut TestAppContext) {
        let (app, mut control) = meeting(cx);
        app.update(cx, |state, cx| {
            let file = demo_decks().remove(0);
            state.share_deck(file.clone(), cx);
            let deck = state.deck_on_stage().expect("it shows at once");
            assert!(deck.is_own && deck.is_deck());
            while control.try_recv_command().is_some() {}

            state.deck_is_ready(&deck.session_id, picture());
            assert!(
                control.try_recv_command().is_none(),
                "nothing is known of it"
            );
            read_file(state);
            state.deck_is_ready("another share", picture());
            assert!(control.try_recv_command().is_none());
            state.deck_is_ready(&deck.session_id, picture());
            let told = control.try_recv_command();
            assert!(matches!(told, Some(CallCommand::ShareDeck(deck)) if deck.name == file.name));

            // What was on the stage before it ends now.
            state.apply_call_update(7, CallUpdate::OwnBoard(None), cx);
            assert!(state.deck_on_stage().is_some());
            state.apply_call_update(7, shared(&file.web_url), cx);
            assert!(state.deck_on_stage().is_some());
            state.deck_is_ready(&deck.session_id, picture());
            let again = std::iter::from_fn(|| control.try_recv_command())
                .any(|command| matches!(command, CallCommand::ShareDeck(_)));
            assert!(!again, "its page was made anew");
            while control.try_recv_command().is_some() {}
            state.stop_call_share(cx);
            assert!(state.deck_on_stage().is_none());
            assert_eq!(control.try_recv_command(), Some(CallCommand::StopBoard));
        });
    }

    #[gpui_kit::test]
    fn the_deck_of_somebody_else_stands_on_the_stage(cx: &mut TestAppContext) {
        let (app, _control) = meeting(cx);
        app.update(cx, |state, cx| {
            let share = |deck| ContentShare {
                session_id: "session".into(),
                presenter: Some("8:orgid:ana".into()),
                subject: "Plans.pptx".into(),
                url: Some("https://files.example/Plans.pptx".into()),
                whiteboard: false,
                app_id: None,
                pass_through: None,
                deck,
            };
            state.apply_call_update(7, CallUpdate::CallId("running".into()), cx);
            state.apply_call_update(7, CallUpdate::Whiteboard(Some(share(None))), cx);
            assert_eq!(state.shared_board(), None, "its viewer is not known");
            let deck = SharedDeck {
                item_id: "item".into(),
                name: "Plans.pptx".into(),
                size: 1,
                etag: String::new(),
                download_url: "https://files.example/deck".into(),
                viewer_url: "https://euc-powerpoint.officeapps.live.com/p/".into(),
                font_catalog_url: None,
                picture_url: None,
            };
            state.apply_call_update(7, CallUpdate::Whiteboard(Some(share(Some(deck)))), cx);
            let shown = state.shared_board().unwrap();
            assert!(shown.is_deck() && !shown.is_own);
            assert_eq!(shown.call_id.as_deref(), Some("running"));
        });
    }

    #[gpui_kit::test]
    fn a_deck_that_teams_does_not_share_leaves_the_stage(cx: &mut TestAppContext) {
        let (app, _control) = meeting(cx);
        app.update(cx, |state, cx| {
            let first = tell_deck(state, cx);
            let second = tell_deck(state, cx);
            state.apply_call_update(7, CallUpdate::DeckNotShared(first), cx);
            assert!(state.deck_on_stage().is_some(), "another one is meant");
            state.apply_call_update(7, CallUpdate::DeckNotShared(second), cx);
            assert!(state.deck_on_stage().is_none());

            tell_deck(state, cx);
            state.apply_call_update(7, shared(&demo_decks()[0].web_url), cx);
            state.apply_call_update(7, shared("https://board.example"), cx);
            assert!(state.deck_on_stage().is_none());
        });
    }

    #[gpui_kit::test]
    fn a_deck_ends_while_teams_still_starts_it(cx: &mut TestAppContext) {
        let (app, mut control) = meeting(cx);
        app.update(cx, |state, cx| {
            state.share_deck(demo_decks().remove(0), cx);
            state.stop_call_share(cx);
            assert!(!stops(&mut control), "Teams knows nothing of it");
            tell_deck(state, cx);
            state.stop_call_share(cx);
            assert!(stops(&mut control));
        });
    }

    #[gpui_kit::test]
    fn a_deck_goes_before_what_was_on_the_stage(cx: &mut TestAppContext) {
        let (app, _control) = meeting(cx);
        app.update(cx, |state, cx| {
            let board = |session: &str| {
                CallUpdate::Whiteboard(Some(ContentShare {
                    session_id: session.into(),
                    presenter: Some("8:orgid:ana".into()),
                    subject: String::new(),
                    url: Some("https://board.example".into()),
                    whiteboard: true,
                    app_id: None,
                    pass_through: None,
                    deck: None,
                }))
            };
            state.apply_call_update(7, board("before"), cx);
            state.share_deck(demo_decks().remove(0), cx);
            assert!(state.deck_on_stage().is_some());
            state.apply_call_update(7, board("after"), cx);
            assert!(state.deck_on_stage().is_none());
        });
    }

    #[gpui_kit::test]
    fn a_file_from_this_computer_stands_on_the_stage_while_it_uploads(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let (app, mut control) = meeting(cx);
        let folder = tempfile::tempdir().unwrap();
        let path = |name: &str| {
            let path = folder.path().join(name);
            std::fs::write(&path, "slides").unwrap();
            path
        };
        app.update(cx, |state, cx| {
            let store = std::sync::Arc::new(store::Store::open_in_memory().unwrap());
            state.engine = Some(crate::app_state::failing_test_engine(store));
            state.share_local_deck(path("notes.txt"), cx);
            assert!(state.deck_on_stage().is_none() && state.notice.is_some());

            state.share_local_deck(path("Plans.pptx"), cx);
            let deck = state.deck_on_stage().expect("it shows at once");
            let upload = state.deck_upload(&deck.session_id);
            assert_eq!(upload, Some(("Plans.pptx".into(), 0)));
            state.deck_is_ready(&deck.session_id, picture());
            assert!(
                !std::iter::from_fn(|| control.try_recv_command())
                    .any(|command| matches!(command, CallCommand::ShareDeck(_)))
            );
            state.stop_call_share(cx);
            assert!(state.deck_on_stage().is_none());
            assert_eq!(state.deck_upload(&deck.session_id), None);
        });
    }

    #[gpui_kit::test]
    fn a_cancelled_upload_stops_and_leaves_the_own_whiteboard_shared(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let (app, mut control) = meeting(cx);
        let (stopped, running) = runtime::spawn_abortable(std::future::pending::<()>());
        app.update(cx, |state, cx| {
            let board = ContentShare {
                session_id: "board".into(),
                presenter: None,
                subject: String::new(),
                url: Some("https://board.example".into()),
                whiteboard: true,
                app_id: None,
                pass_through: None,
                deck: None,
            };
            state.apply_call_update(7, CallUpdate::OwnBoard(Some(board)), cx);
            let upload = Upload {
                name: "Plans.pptx".into(),
                percent: watch::channel(0).1,
                running,
            };
            state.show_own_deck(watch::channel(None).1, Some(upload), cx);
            assert!(state.own_deck().is_some());
            state.cancel_deck_upload(cx);
            assert!(state.own_deck().is_none());
            assert!(!stops(&mut control));
            assert!(state.call.as_ref().unwrap().model.own_board.is_some());
        });
        let handle = app_base::runtime::handle();
        assert!(handle.block_on(stopped).is_err(), "the upload was stopped");
    }

    #[gpui_kit::test]
    fn an_upload_that_fails_gives_no_deck(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let (app, _control) = meeting(cx);
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("Plans.pptx");
        std::fs::write(&path, "slides").unwrap();
        let deck = app.update(cx, |state, cx| {
            let store = std::sync::Arc::new(store::Store::open_in_memory().unwrap());
            state.engine = Some(crate::app_state::failing_test_engine(store));
            state.share_local_deck(path, cx);
            state.own_deck().unwrap().clone()
        });
        let runtime = app_base::runtime::handle();
        assert_eq!(runtime.block_on(deck.uploaded()), None);
    }

    #[test]
    fn an_empty_file_is_not_uploaded() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("Plans.pptx");
        std::fs::write(&path, "").unwrap();
        let store = std::sync::Arc::new(store::Store::open_in_memory().unwrap());
        let engine = crate::app_state::failing_test_engine(store);
        let uploading = upload_deck(&engine, "19:meeting@thread.v2", &path, |_| {});
        let uploaded = app_base::runtime::handle().block_on(uploading);
        assert_eq!(uploaded.unwrap(), None);
    }

    #[gpui_kit::test]
    fn a_deck_that_gets_ready_gives_way_to_another_share(cx: &mut TestAppContext) {
        let (app, _control) = meeting(cx);
        app.update(cx, |state, cx| {
            state.share_deck(demo_decks().remove(0), cx);
            state.start_portal_share(calling::ShareKind::Screen, cx);
            assert!(state.deck_on_stage().is_none());
        });
    }
}
