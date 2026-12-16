use std::collections::HashMap;
use std::io::Write as _;
use std::path::PathBuf;
use std::rc::Rc;

use chatsvc::{
    Attendance, Occurrence, Recap, RecordingDetails, TranscriptFormat, TranscriptTurn,
    days_until_expiry,
};
use chrono::{DateTime, Utc};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::*;

use super::ConversationView;
use crate::app_state::{AppState, Selection};
use crate::channel_files::SharedContent;
use crate::demo_recap;
use crate::downloads::{self, DownloadState};
use crate::i18n::tr;
use crate::notice::short_error;
use crate::recap::{Load, delete_question, save_name};
use crate::rows::{MeetingInfo, MeetingSlot, RecapCard, RecordingSummary, Row};
use crate::runtime;
use crate::views::channel_tabs::{ChannelPane, render_chat_bar};
use crate::views::recap_tab::{RecapCommand, RecapDownload, RecapRun, RecapView, render_recap};
use crate::views::shared_tab::{SharedCommand, SharedRun};

const SEARCH_PLACEHOLDER: &str = "conversation.recap.search_transcript";
const RECORDING_EXTENSION: &str = "mp4";
const EXPIRY_OCCURRENCES: usize = 3;
const EXPIRY_CACHE_PREFIX: &str = "recording_expiry/";

pub(super) fn search_input(
    window: &mut Window,
    cx: &mut Context<ConversationView>,
) -> Entity<InputState> {
    cx.new(|cx| InputState::new(window, cx).placeholder(tr(SEARCH_PLACEHOLDER)))
}

/// What a meeting chat's cached recording events looked like when its occurrences were listed
/// (see [`store::Store::recording_events`]).
type RecordingsKey = (u64, Option<DateTime<Utc>>, u64);

/// Meeting chats whose listing is kept; the one listed longest ago goes first.
const MAX_LISTED_CHATS: usize = 32;

/// Values kept per conversation id, at most [`MAX_LISTED_CHATS`]: storing one more drops the entry
/// stored longest ago.
struct Listed<V> {
    entries: std::collections::VecDeque<(String, V)>,
}

impl<V> Default for Listed<V> {
    fn default() -> Self {
        Listed {
            entries: std::collections::VecDeque::new(),
        }
    }
}

impl<V> Listed<V> {
    fn get(&self, conversation_id: &str) -> Option<&V> {
        self.entries
            .iter()
            .find(|(id, _)| id == conversation_id)
            .map(|(_, value)| value)
    }

    fn insert(&mut self, conversation_id: String, value: V) {
        self.entries.retain(|(id, _)| *id != conversation_id);
        if self.entries.len() >= MAX_LISTED_CHATS {
            self.entries.pop_front();
        }
        self.entries.push_back((conversation_id, value));
    }
}

pub(super) struct RecapState {
    listing: Load<Vec<Occurrence>>,
    /// The walk listing the occurrences; aborted when the view moves on.
    listing_task: Option<tokio::task::AbortHandle>,
    pending_timer: Option<(DateTime<Utc>, Task<()>)>,
    /// Occurrences listed this session per meeting chat, kept until a recording event arrives
    /// (the last [`MAX_LISTED_CHATS`] chats listed).
    listed: Listed<(RecordingsKey, Vec<Occurrence>)>,
    selected: usize,
    target: Option<RecapCard>,
    transcript_first: bool,
    details: Load<RecordingDetails>,
    transcript: Load<Vec<TranscriptTurn>>,
    attendance: Load<Attendance>,
    query: String,
    downloads: HashMap<RecapDownload, DownloadState>,
    generation: u64,
    // Selecting an occurrence invalidates pane requests, but the chat's tile
    // summaries must still arrive when the user returns to the conversation.
    listing_generation: u64,
    expiry_days: HashMap<String, i64>,
    summaries: HashMap<String, RecordingSummary>,
    requested: std::collections::HashSet<String>,
    loading_summaries: bool,
    refreshing_recording: Option<String>,
    slots: Vec<MeetingSlot>,
}

impl RecapState {
    fn unrequested_occurrence(&self, id: &str) -> Option<&Occurrence> {
        if self.loading_summaries || self.requested.contains(id) || self.summaries.contains_key(id)
        {
            return None;
        }
        self.listing
            .ready()?
            .iter()
            .find(|item| item.message_id == id)
    }
}

impl Default for RecapState {
    fn default() -> Self {
        RecapState {
            listing: Load::Loading,
            listing_task: None,
            pending_timer: None,
            listed: Listed::default(),
            selected: 0,
            target: None,
            transcript_first: false,
            details: Load::Loading,
            transcript: Load::Loading,
            attendance: Load::Loading,
            query: String::new(),
            downloads: HashMap::new(),
            generation: 0,
            listing_generation: 0,
            expiry_days: HashMap::new(),
            summaries: HashMap::new(),
            requested: Default::default(),
            loading_summaries: false,
            refreshing_recording: None,
            slots: Vec::new(),
        }
    }
}

enum SaveEvent {
    Progress(u8),
    Finished(Result<PathBuf, String>),
}

fn recording_summary(details: &RecordingDetails, turns: &[TranscriptTurn]) -> RecordingSummary {
    let count = turns
        .iter()
        .map(|turn| turn.speaker.trim().to_lowercase())
        .filter(|name| !name.is_empty())
        .collect::<std::collections::HashSet<_>>()
        .len();
    RecordingSummary {
        duration_seconds: details.duration_seconds,
        transcript: details.transcript_id.is_some() || details.ams_transcript.is_some(),
        speakers: (count > 0).then_some(count),
    }
}

fn saved_occurrence(card: &RecapCard) -> Option<Occurrence> {
    use session::trusted_url::{HostRule, trusted_https_url};
    let recording = card.recording.as_ref()?;
    let url = recording.url.as_deref()?;
    trusted_https_url(url, &[HostRule::Domain("sharepoint.com")])?;
    Some(Occurrence {
        message_id: recording.message_id.clone(),
        call_id: Some(card.call_id.clone()),
        started_at: Some(card.started_at),
        ams_transcript: None,
        recording_url: url.to_owned(),
        recording_name: None,
        duration_seconds: None,
        organizer_id: None,
        audio_only: false,
    })
}

fn occurrence_index(card: &RecapCard, occurrences: &[Occurrence]) -> Option<usize> {
    let Some(recording) = &card.recording else {
        // A retry can find a completed upload before the save event syncs.
        // Never use the meeting title or the thread's most recent occurrence.
        return occurrences.iter().position(|item| {
            !card.call_id.is_empty() && item.call_id.as_deref() == Some(card.call_id.as_str())
        });
    };
    occurrences
        .iter()
        .position(|item| item.message_id == recording.message_id)
        .or_else(|| {
            occurrences.iter().position(|item| {
                !item.recording_url.is_empty()
                    && Some(item.recording_url.as_str()) == recording.url.as_deref()
            })
        })
}

impl ConversationView {
    fn is_meeting_chat(&self, cx: &App) -> bool {
        let Some(Selection::Chat(chat_id)) =
            self.current.as_ref().map(|current| &current.selection)
        else {
            return false;
        };
        self.app
            .read(cx)
            .sidebar
            .chats
            .iter()
            .any(|chat| &chat.id == chat_id && chat.kind.eq_ignore_ascii_case("meeting"))
    }

    fn occurrences(&self) -> &[Occurrence] {
        self.recap.listing.ready().map_or(&[], Vec::as_slice)
    }

    fn selected_occurrence(&self) -> Option<Occurrence> {
        self.occurrences().get(self.recap.selected).cloned()
    }

    pub(super) fn recap_active(&self) -> bool {
        self.pane == ChannelPane::Recap
            && (self.recap.target.is_some() || !self.occurrences().is_empty())
    }

    pub(super) fn on_recap_search_event(
        &mut self,
        input: &Entity<InputState>,
        event: &InputEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(event, InputEvent::Change) {
            self.recap.query = input.read(cx).value().to_string();
            cx.notify();
        }
    }

    /// Listing the occurrences walks the chat's message pages (up to 40 of 200), so it runs at
    /// most once per meeting chat and session until a recording event arrives, and stops when the
    /// view moves to another conversation.
    pub(super) fn reset_recap(&mut self, cx: &mut Context<Self>) {
        self.list_recap(None, false, cx);
    }

    fn list_recap(
        &mut self,
        target: Option<RecapCard>,
        transcript_first: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(task) = self.recap.listing_task.take() {
            task.abort();
        }
        self.recap = RecapState {
            generation: self.recap.generation + 1,
            listing_generation: self.recap.listing_generation + 1,
            listed: std::mem::take(&mut self.recap.listed),
            target,
            transcript_first,
            query: self.recap_search.read(cx).value().to_string(),
            ..RecapState::default()
        };
        if !self.is_meeting_chat(cx) {
            return;
        }
        let Some(conversation_id) = self.conversation_id() else {
            return;
        };
        let state = self.app.read(cx);
        let (demo, engine) = (state.mode.demo, state.engine.clone());
        if demo {
            let now = Utc::now();
            let occurrences = demo_recap::occurrences(&conversation_id, now);
            self.recap.expiry_days = occurrences
                .iter()
                .filter_map(|occurrence| {
                    let expires_at = demo_recap::details(occurrence, now).expires_at?;
                    Some((
                        occurrence.message_id.clone(),
                        days_until_expiry(expires_at, now),
                    ))
                })
                .collect();
            for occurrence in &occurrences {
                let details = demo_recap::details(occurrence, now);
                self.recap.summaries.insert(
                    occurrence.message_id.clone(),
                    recording_summary(&details, &demo_recap::transcript()),
                );
            }
            self.recap.listing = Load::Ready(occurrences);
            self.resolve_recap_target(cx);
            return;
        }
        let Some(engine) = engine else {
            return;
        };
        self.recap.expiry_days = expiry_days(&cached_expiry(state, &conversation_id), Utc::now());
        let recordings = state.store.recording_events(&conversation_id).ok();
        if let Some((_, occurrences)) =
            self.recap
                .listed
                .get(&conversation_id)
                .filter(|(listed_with, _)| {
                    self.recap.target.is_none() && recordings.as_ref() == Some(listed_with)
                })
        {
            let occurrences = occurrences.clone();
            self.load_recording_summaries(&occurrences, cx);
            self.recap.listing = Load::Ready(occurrences);
            if self.pane == ChannelPane::Recap {
                self.select_occurrence(0, cx);
            }
            return;
        }
        let generation = self.recap.generation;
        let walked_id = conversation_id.clone();
        let (receiver, task) = runtime::spawn_abortable(async move {
            Recap::new(engine.remote().session())
                .occurrences(&walked_id)
                .await
        });
        self.recap.listing_task = Some(task);
        cx.spawn(async move |this, cx| {
            let outcome = match receiver.await {
                Ok(Ok(occurrences)) => Ok(occurrences),
                Ok(Err(error)) => Err(short_error(&error)),
                Err(error) => Err(short_error(&error)),
            };
            this.update(cx, |this, cx| {
                if generation != this.recap.generation {
                    return;
                }
                this.recap.listing_task = None;
                this.recap.listing = match outcome {
                    Ok(occurrences) => {
                        if let Some(recordings) = recordings {
                            this.recap
                                .listed
                                .insert(conversation_id, (recordings, occurrences.clone()));
                        }
                        this.load_recording_summaries(&occurrences, cx);
                        Load::Ready(occurrences)
                    }
                    Err(reason) => Load::Failed(reason),
                };
                this.resolve_recap_target(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    // Virtualized rows ask for older occurrences as they become visible.
    // Keep one batch in flight, and recheck the viewport when it completes.
    pub(super) fn request_visible_recap(&mut self, thread: &str, id: &str, cx: &mut Context<Self>) {
        if self.conversation_id().as_deref() != Some(thread) {
            return;
        }
        let Some(item) = self.recap.unrequested_occurrence(id).cloned() else {
            return;
        };
        self.load_recording_summaries(&[item], cx);
    }

    /// Refresh recent tiles from SharePoint and the meeting calendar. Only
    /// counts and timing survive the fetch, never the transcript itself.
    fn load_recording_summaries(&mut self, occurrences: &[Occurrence], cx: &mut Context<Self>) {
        let (Some(engine), Some(conversation_id)) =
            (self.app.read(cx).engine.clone(), self.conversation_id())
        else {
            return;
        };
        let newest: Vec<Occurrence> = occurrences
            .iter()
            .take(EXPIRY_OCCURRENCES)
            .cloned()
            .collect();
        if newest.is_empty() {
            return;
        }
        self.recap
            .requested
            .extend(newest.iter().map(|o| o.message_id.clone()));
        self.recap.loading_summaries = true;
        let generation = self.recap.listing_generation;
        let thread = conversation_id.clone();
        let scheduled = self.meeting_info(self.app.read(cx)).slots;
        let receiver = runtime::spawn(async move {
            let recap = Recap::new(engine.remote().session());
            let mut found = Vec::new();
            let mut slots: Vec<MeetingSlot> = Vec::new();
            let mut summaries = HashMap::new();
            for occurrence in newest {
                if let Ok((details, turns)) = recap.recording_with_transcript(&occurrence).await {
                    let turns = turns.unwrap_or_default();
                    summaries.insert(
                        occurrence.message_id.clone(),
                        recording_summary(&details, &turns),
                    );
                    found.push((occurrence.message_id, details.expires_at));
                }
                if let Some(start) = occurrence.started_at
                    && !scheduled
                        .iter()
                        .chain(&slots)
                        .any(|slot| slot.start <= start && start <= slot.end)
                    && let Ok(events) = chatsvc::Calendar::new(engine.remote().session())
                        .calendar_view(
                            start - chrono::Duration::days(1),
                            start + chrono::Duration::days(1),
                        )
                        .await
                {
                    slots.extend(
                        events
                            .into_iter()
                            .filter(|e| {
                                !e.cancelled && e.thread_id.as_deref() == Some(thread.as_str())
                            })
                            .map(|e| MeetingSlot {
                                start: e.start,
                                end: e.end,
                            }),
                    );
                }
            }
            (found, summaries, slots)
        });
        cx.spawn(async move |this, cx| {
            let result = receiver.await;
            this.update(cx, |this, cx| {
                if this.recap.listing_generation != generation
                    || this.conversation_id().as_deref() != Some(conversation_id.as_str())
                {
                    return;
                }
                this.recap.loading_summaries = false;
                cx.notify();
                let Ok((found, mut summaries, mut slots)) = result else {
                    return;
                };
                slots.extend(this.recap.slots.iter().copied());
                slots.sort_by_key(|s| (s.start, s.end));
                slots.dedup();
                let state = this.app.read(cx);
                let mut cached = cached_expiry(state, &conversation_id);
                cached.extend(
                    found
                        .into_iter()
                        .filter_map(|(message_id, expires_at)| Some((message_id, expires_at?))),
                );
                if let Ok(json) = serde_json::to_string(&cached) {
                    let key = format!("{EXPIRY_CACHE_PREFIX}{conversation_id}");
                    state.store.set_meta(&key, &json).ok();
                }
                let expiry = expiry_days(&cached, Utc::now());
                // A fresh saved-event lookup can finish before the older listing.
                for (id, previous) in &this.recap.summaries {
                    let summary = summaries.entry(id.clone()).or_insert(*previous);
                    summary.transcript |= previous.transcript;
                    summary.speakers = summary.speakers.or(previous.speakers);
                }
                if expiry != this.recap.expiry_days
                    || summaries != this.recap.summaries
                    || slots != this.recap.slots
                {
                    this.recap.summaries = summaries;
                    this.recap.slots = slots;
                    this.recap.expiry_days = expiry;
                    this.rebuild(false, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn meeting_info(&self, app: &AppState) -> MeetingInfo {
        let Some(current) = self.current.as_ref() else {
            return MeetingInfo::default();
        };
        let conversation_id = current.selection.conversation_id();
        MeetingInfo {
            title: Some(current.title.clone()),
            slots: app
                .calendar_events
                .iter()
                .filter(|event| {
                    !event.cancelled && event.thread_id.as_deref() == Some(conversation_id)
                })
                .map(|event| MeetingSlot {
                    start: event.start,
                    end: event.end,
                })
                .chain(self.recap.slots.iter().copied())
                .collect(),
            recording_urls: self
                .occurrences()
                .iter()
                .filter(|item| {
                    !item.recording_url.is_empty()
                        && self.recap.requested.contains(&item.message_id)
                })
                .map(|item| (item.message_id.clone(), item.recording_url.clone()))
                .collect(),
            summaries: self.recap.summaries.clone(),
            expiry_days: self.recap.expiry_days.clone(),
        }
    }

    pub(super) fn open_recap_card(
        &mut self,
        card: RecapCard,
        transcript_first: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.is_meeting_chat(cx) {
            if let Some(url) = card.recording.as_ref().and_then(|r| r.url.as_deref()) {
                app_base::open_link::open_url(cx, url);
            }
            return;
        }
        self.pane = ChannelPane::Recap;
        self.refresh_shared_items(cx);
        self.recap.transcript_first = transcript_first;
        if card.recording.is_some()
            && occurrence_index(&card, self.occurrences()).is_none()
            && self.recap.listing_task.is_none()
        {
            self.list_recap(Some(card), transcript_first, cx);
        } else {
            self.recap.target = Some(card);
            self.resolve_recap_target(cx);
        }
        cx.notify();
    }

    fn resolve_recap_target(&mut self, cx: &mut Context<Self>) {
        if self.pane != ChannelPane::Recap {
            return;
        }
        // Never substitute the newest recording for a different meeting in a series.
        let index = match &self.recap.target {
            Some(card) => occurrence_index(card, self.occurrences()),
            None => Some(0),
        };
        if let Some(index) = index {
            self.select_occurrence(index, cx);
        }
    }

    // The saved notice often arrives after the occurrence listing, and the
    // transcript can take longer. Poll just this item, never the whole chat.
    fn refresh_recent_recording(&mut self, card: &RecapCard, cx: &mut Context<Self>) {
        let Some(recording) = &card.recording else {
            return;
        };
        if card.speakers.is_some()
            || self.recap.refreshing_recording.as_ref() == Some(&recording.message_id)
            || card.ended_at < Utc::now() - chrono::Duration::minutes(15)
            || self.app.read(cx).mode.demo
        {
            return;
        }
        let Some(engine) = self.app.read(cx).engine.clone() else {
            return;
        };
        let Some(thread) = self.conversation_id() else {
            return;
        };
        let mut source =
            occurrence_index(card, self.occurrences()).map(|i| self.occurrences()[i].clone());
        let fallback = saved_occurrence(card);
        let id = recording.message_id.clone();
        self.recap.refreshing_recording = Some(id.clone());
        let generation = self.recap.listing_generation;
        cx.spawn(async move |this, cx| {
            for delay in [5, 20, 60, 120] {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(delay))
                    .await;
                let current = |view: &Self| {
                    view.recap.listing_generation == generation
                        && view.recap.refreshing_recording.as_ref() == Some(&id)
                        && !view
                            .recap
                            .summaries
                            .get(&id)
                            .is_some_and(|s| s.speakers.is_some())
                };
                if !this.update(cx, |view, _| current(view)).unwrap_or(false) {
                    break;
                }
                let engine = engine.clone();
                let item = source.clone();
                let fallback = fallback.clone();
                let thread = thread.clone();
                let saved_id = id.clone();
                let result = runtime::spawn(async move {
                    let item = match item {
                        Some(item) => item,
                        None => {
                            // AMS-only notices carry their transcript link in the
                            // original message, outside the stored recording URL.
                            let page = chatsvc::ChatListing::new(engine.remote().session())
                                .messages(&thread, 50)
                                .await;
                            page.ok()
                                .and_then(|page| {
                                    let events = chatsvc::graph_events::graph_event_page(
                                        &thread,
                                        &serde_json::json!({"messages":page.messages}),
                                    );
                                    chatsvc::recap::parse_occurrences(&events)
                                        .into_iter()
                                        .find(|o| o.message_id == saved_id)
                                })
                                .or(fallback)?
                        }
                    };
                    let recap = Recap::new(engine.remote().session());
                    let (details, turns) = recap.recording_with_transcript(&item).await.ok()?;
                    let turns = turns.ok()?;
                    if details.transcript_id.is_none() && details.ams_transcript.is_none() {
                        return None;
                    }
                    Some((item, recording_summary(&details, &turns)))
                })
                .await;
                if let Ok(Some((item, summary))) = result {
                    source = Some(item);
                    this.update(cx, |view, cx| {
                        if current(view) && view.recap.summaries.get(&id) != Some(&summary) {
                            view.recap.summaries.insert(id.clone(), summary);
                            view.rebuild(false, cx);
                        }
                    })
                    .ok();
                    if summary.speakers.is_some() {
                        break;
                    }
                }
            }
        })
        .detach();
    }

    fn schedule_pending_recaps(&mut self, rows: &[Row], cx: &mut Context<Self>) {
        let now = Utc::now();
        let deadline = rows
            .iter()
            .filter_map(|row| {
                let Row::Message(message) = row else {
                    return None;
                };
                message.call.as_ref()?.recap.as_ref()?.pending_deadline()
            })
            .chain(
                self.recap
                    .target
                    .as_ref()
                    .and_then(RecapCard::pending_deadline),
            )
            .filter(|deadline| *deadline > now)
            .min();
        if self.recap.pending_timer.as_ref().map(|(at, _)| *at) == deadline {
            return;
        }
        self.recap.pending_timer = deadline.map(|at| {
            let delay = (at - now).to_std().unwrap_or_default();
            let timer = cx.spawn(async move |this, cx| {
                cx.background_executor().timer(delay).await;
                this.update(cx, |view, cx| {
                    view.recap.pending_timer = None;
                    view.rebuild(false, cx);
                    cx.notify();
                })
                .ok();
            });
            (at, timer)
        });
    }

    pub(super) fn sync_recap_rows(&mut self, rows: &[Row], cx: &mut Context<Self>) {
        self.schedule_pending_recaps(rows, cx);
        if let Some(card) = rows.iter().rev().find_map(|row| {
            let Row::Message(message) = row else {
                return None;
            };
            message.call.as_ref()?.recap.as_ref()
        }) {
            self.refresh_recent_recording(card, cx);
        }
        let Some(target) = &self.recap.target else {
            return;
        };
        if target.recording.is_some() {
            return;
        }
        let saved = rows.iter().find_map(|row| {
            let Row::Message(message) = row else {
                return None;
            };
            let card = message.call.as_ref()?.recap.as_ref()?;
            (card.call_id == target.call_id
                && (card.recording.is_some() || card.recording_failed != target.recording_failed))
                .then(|| card.clone())
        });
        if let Some(card) = saved {
            if card.recording.is_some() {
                self.list_recap(Some(card), self.recap.transcript_first, cx);
            } else {
                self.recap.target = Some(card);
            }
        }
    }

    pub(super) fn open_recap_pane(&mut self, cx: &mut Context<Self>) {
        self.refresh_shared_items(cx);
        if self.recap.target.is_some() {
            self.resolve_recap_target(cx);
        } else if matches!(self.recap.details, Load::Loading) {
            self.select_occurrence(self.recap.selected, cx);
        }
    }

    fn select_occurrence(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(occurrence) = self.occurrences().get(index).cloned() else {
            return;
        };
        self.recap.target = None;
        self.recap.selected = index;
        self.recap.details = Load::Loading;
        self.recap.transcript = Load::Loading;
        self.recap.attendance = Load::Loading;
        self.recap.downloads.clear();
        self.recap.generation += 1;
        let generation = self.recap.generation;
        cx.notify();
        let state = self.app.read(cx);
        let (demo, engine) = (state.mode.demo, state.engine.clone());
        if demo {
            let now = Utc::now();
            self.recap.details = Load::Ready(demo_recap::details(&occurrence, now));
            self.recap.transcript = Load::Ready(demo_recap::transcript());
            self.recap.attendance = Load::Ready(demo_recap::attendance(now));
            return;
        }
        let (Some(engine), Some(conversation_id)) = (engine, self.conversation_id()) else {
            return;
        };
        let attendance_engine = engine.clone();
        let loaded = runtime::spawn(async move {
            let recap = Recap::new(engine.remote().session());
            let (details, transcript) = recap.recording_with_transcript(&occurrence).await?;
            let transcript = transcript.map_err(|error| short_error(&error));
            Ok::<_, chatsvc::TranscriptError>((details, transcript))
        });
        let attendance = runtime::spawn(async move {
            Recap::new(attendance_engine.remote().session())
                .attendance(&conversation_id)
                .await
        });
        cx.spawn(async move |this, cx| {
            let loaded = match loaded.await {
                Ok(Ok(loaded)) => Ok(loaded),
                Ok(Err(error)) => Err(short_error(&error)),
                Err(error) => Err(short_error(&error)),
            };
            this.update(cx, |this, cx| {
                if generation != this.recap.generation {
                    return;
                }
                match loaded {
                    Ok((details, transcript)) => {
                        this.recap.details = Load::Ready(details);
                        this.recap.transcript = transcript.map_or_else(Load::Failed, Load::Ready);
                    }
                    Err(reason) => {
                        this.recap.details = Load::Failed(reason.clone());
                        this.recap.transcript = Load::Failed(reason);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let outcome = match attendance.await {
                Ok(Ok(attendance)) => Ok(attendance),
                Ok(Err(error)) => Err(short_error(&error)),
                Err(error) => Err(short_error(&error)),
            };
            this.update(cx, |this, cx| {
                if generation != this.recap.generation {
                    return;
                }
                this.recap.attendance = match outcome {
                    Ok(attendance) => Load::Ready(attendance),
                    Err(reason) => Load::Failed(reason),
                };
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn render_chat_tab_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.in_chat() {
            return None;
        }
        let with_recap = (self.recap.target.is_some() || !self.occurrences().is_empty())
            && self.is_meeting_chat(cx);
        let view = cx.weak_entity();
        let select = Rc::new(move |pane, cx: &mut App| {
            view.update(cx, |this, cx| this.select_pane(pane, cx)).ok();
        });
        Some(render_chat_bar(self.pane, with_recap, select))
    }

    pub(super) fn render_recap(&self, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.weak_entity();
        let run: RecapRun = Rc::new(move |command, window, cx| {
            view.update(cx, |this, cx| this.run_recap(command, window, cx))
                .ok();
        });
        let rows = self.rows.borrow();
        let card = self.recap.target.as_ref().or_else(|| {
            rows.iter().find_map(|row| {
                let Row::Message(message) = row else {
                    return None;
                };
                let card = message.call.as_ref()?.recap.as_ref()?;
                (occurrence_index(card, self.occurrences()) == Some(self.recap.selected))
                    .then_some(card)
            })
        });
        let thumbnail = card
            .and_then(|card| card.recording.as_ref())
            .and_then(|recording| recording.thumbnail.as_ref())
            .and_then(|image| self.app.read(cx).directory.image(&image.url))
            .map(|entry| entry.path.clone());
        let interval = card
            .map(|card| (card.started_at, card.ended_at))
            .or_else(|| {
                let occurrence = self.occurrences().get(self.recap.selected)?;
                let start = occurrence.started_at?;
                let duration =
                    chrono::Duration::try_seconds(occurrence.duration_seconds?.try_into().ok()?)?;
                Some((start, start.checked_add_signed(duration)?))
            });
        let file_indices: Rc<Vec<usize>> = Rc::new(
            self.shared
                .items
                .iter()
                .enumerate()
                .filter(|(_, item)| {
                    let SharedContent::File(file) = &item.content else {
                        return false;
                    };
                    interval.is_some_and(|(start, end)| (start..=end).contains(&item.created_at))
                        || card.is_some_and(|card| {
                            file.kind == teams_core::FileKind::Loop
                                && item.created_at > card.ended_at
                                && item.created_at <= card.ended_at + chrono::Duration::minutes(5)
                                && card.files.contains(file)
                        })
                })
                .map(|(index, _)| index)
                .collect(),
        );
        let file_states = self.item_download_states();
        let files = file_indices
            .iter()
            .map(|index| self.shared.items[*index].clone())
            .collect::<Vec<_>>();
        let file_labels = file_indices
            .iter()
            .map(|index| {
                crate::views::shared_tab::download_label(
                    file_states.get(*index).and_then(Option::as_ref),
                )
            })
            .collect();
        let file_run: SharedRun = {
            let view = cx.weak_entity();
            Rc::new(move |command, window, cx| {
                let command = match command {
                    SharedCommand::OpenItem(index) => SharedCommand::OpenItem(file_indices[index]),
                    SharedCommand::JumpToPost(index) => {
                        SharedCommand::JumpToPost(file_indices[index])
                    }
                    other => other,
                };
                view.update(cx, |this, cx| {
                    if matches!(command, SharedCommand::JumpToPost(_)) {
                        this.pane = ChannelPane::Posts;
                    }
                    this.run_shared(command, window, cx)
                })
                .ok();
            })
        };
        let can_delete = self.can_delete_recording(cx);
        render_recap(
            RecapView {
                occurrences: self.occurrences(),
                thumbnail,
                transcript_first: self.recap.transcript_first,
                pending: self.recap.target.as_ref().map(|card| {
                    if let Some(key) = card.recording_issue(Utc::now()) {
                        Load::Failed(tr(key))
                    } else if card.recording.is_none() {
                        Load::Ready(())
                    } else {
                        match &self.recap.listing {
                            Load::Loading => Load::Loading,
                            Load::Failed(error) => Load::Failed(error.clone()),
                            Load::Ready(_) => Load::Failed(crate::recap::empty_recap()),
                        }
                    }
                }),
                selected: self.recap.selected,
                details: &self.recap.details,
                transcript: &self.recap.transcript,
                attendance: &self.recap.attendance,
                search: &self.recap_search,
                query: &self.recap.query,
                can_delete,
                recording_state: self.recap.downloads.get(&RecapDownload::Recording),
                vtt_state: self
                    .recap
                    .downloads
                    .get(&RecapDownload::Transcript(TranscriptFormat::Vtt)),
                docx_state: self
                    .recap
                    .downloads
                    .get(&RecapDownload::Transcript(TranscriptFormat::Docx)),
                files: &files,
                file_labels,
                file_run,
                now: Utc::now(),
            },
            &run,
        )
    }

    fn can_delete_recording(&self, cx: &App) -> bool {
        let my_user_id = self
            .app
            .read(cx)
            .directory
            .me
            .as_ref()
            .map(|me| me.user_id.as_str());
        match (self.selected_occurrence(), my_user_id) {
            (Some(occurrence), Some(my_user_id)) => {
                !occurrence.recording_url.is_empty()
                    && occurrence.organizer_id.as_deref() == Some(my_user_id)
            }
            _ => false,
        }
    }

    fn run_recap(&mut self, command: RecapCommand, window: &mut Window, cx: &mut Context<Self>) {
        match command {
            RecapCommand::Occurrence(index) => self.select_occurrence(index, cx),
            RecapCommand::Retry => {
                if let Some(card) = self.recap.target.clone() {
                    self.list_recap(Some(card), self.recap.transcript_first, cx);
                } else {
                    self.select_occurrence(self.recap.selected, cx);
                }
            }
            RecapCommand::Play => {
                if let Some(occurrence) = self.selected_occurrence()
                    && !occurrence.recording_url.is_empty()
                    && !crate::inline_video::play(
                        crate::views::recap_tab::player_key(&occurrence),
                        &occurrence.recording_url,
                        window,
                        cx,
                    )
                {
                    app_base::open_link::open_url(cx, &occurrence.recording_url);
                }
            }
            RecapCommand::Download(download) => self.pick_save_target(download, cx),
            RecapCommand::AskDelete => self.confirm_delete(window, cx),
        }
    }

    fn confirm_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.weak_entity();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let view = view.clone();
            let cancel = Button::new("recap-delete-cancel")
                .label(tr("common.cancel"))
                .on_click(|_, window, cx| window.close_dialog(cx));
            let delete = Button::new("recap-delete-confirm")
                .label(tr("common.delete"))
                .danger()
                .on_click(move |_, window, cx| {
                    view.update(cx, |this, cx| this.delete_recording(cx)).ok();
                    window.close_dialog(cx);
                });
            alert
                .title(delete_question())
                .footer(DialogFooter::new().child(cancel).child(delete))
                .on_ok(|_, _, _| false)
        });
    }

    fn delete_recording(&mut self, cx: &mut Context<Self>) {
        let (Some(occurrence), Some(details)) = (
            self.selected_occurrence(),
            self.recap.details.ready().cloned(),
        ) else {
            return;
        };
        let state = self.app.read(cx);
        let (demo, engine) = (state.mode.demo, state.engine.clone());
        if demo {
            self.finish_delete(&occurrence, Ok(()), cx);
            return;
        }
        let Some(engine) = engine else {
            return;
        };
        let receiver = runtime::spawn(async move {
            Recap::new(engine.remote().session())
                .delete_recording(&details)
                .await
        });
        cx.spawn(async move |this, cx| {
            let outcome = match receiver.await {
                Ok(Ok(())) => Ok(()),
                Ok(Err(error)) => Err(short_error(&error)),
                Err(error) => Err(short_error(&error)),
            };
            this.update(cx, |this, cx| this.finish_delete(&occurrence, outcome, cx))
                .ok();
        })
        .detach();
    }

    fn finish_delete(
        &mut self,
        occurrence: &Occurrence,
        outcome: Result<(), String>,
        cx: &mut Context<Self>,
    ) {
        if let Err(reason) = outcome {
            self.notice = Some(crate::i18n::tr_with(
                "conversation.notice.recording_not_deleted",
                &[("reason", &reason)],
            ));
            cx.notify();
            return;
        }
        if let Some(id) = self.conversation_id() {
            self.recap.listed.entries.retain(|(chat, _)| chat != &id);
        }
        let remaining: Vec<Occurrence> = self
            .occurrences()
            .iter()
            .filter(|other| other.message_id != occurrence.message_id)
            .cloned()
            .collect();
        let empty = remaining.is_empty();
        self.recap.listing = Load::Ready(remaining);
        if empty {
            self.pane = ChannelPane::Posts;
            cx.notify();
        } else {
            self.select_occurrence(0, cx);
        }
    }

    fn pick_save_target(&mut self, download: RecapDownload, cx: &mut Context<Self>) {
        let Some(occurrence) = self.selected_occurrence() else {
            return;
        };
        if matches!(
            self.recap.downloads.get(&download),
            Some(DownloadState::Saving(_))
        ) {
            return;
        }
        let extension = match download {
            RecapDownload::Recording => RECORDING_EXTENSION,
            RecapDownload::Transcript(format) => format.query(),
        };
        let name = save_name(&occurrence, extension);
        let receiver = cx.prompt_for_new_path(&downloads::downloads_directory(), Some(&name));
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(target))) = receiver.await {
                this.update(cx, |this, cx| {
                    this.save_to(download, occurrence, target, cx)
                })
                .ok();
            }
        })
        .detach();
    }

    fn save_to(
        &mut self,
        download: RecapDownload,
        occurrence: Occurrence,
        target: PathBuf,
        cx: &mut Context<Self>,
    ) {
        self.recap
            .downloads
            .insert(download, DownloadState::Saving(0));
        cx.notify();
        let generation = self.recap.generation;
        let state = self.app.read(cx);
        let (demo, engine) = (state.mode.demo, state.engine.clone());
        let details = self.recap.details.ready().cloned();
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel::<SaveEvent>();
        if demo {
            let outcome = std::fs::write(&target, demo_recap::DEMO_FILE_BYTES)
                .map(|_| target)
                .map_err(|error| short_error(&error));
            self.recap
                .downloads
                .insert(download, finished_state(outcome));
            return;
        }
        let (Some(engine), Some(details)) = (engine, details) else {
            self.recap.downloads.insert(
                download,
                DownloadState::Failed(crate::i18n::tr("conversation.notice.not_connected")),
            );
            return;
        };
        drop(runtime::spawn(async move {
            let outcome =
                save_download(&engine, download, &occurrence, &details, target, &sender).await;
            let _ = sender.send(SaveEvent::Finished(outcome));
        }));
        cx.spawn(async move |this, cx| {
            while let Some(event) = receiver.recv().await {
                let updated = this.update(cx, |this, cx| {
                    if generation == this.recap.generation {
                        match event {
                            SaveEvent::Progress(percent) => {
                                this.recap
                                    .downloads
                                    .insert(download, DownloadState::Saving(percent));
                            }
                            SaveEvent::Finished(outcome) => {
                                this.recap
                                    .downloads
                                    .insert(download, finished_state(outcome));
                            }
                        }
                    }
                    cx.notify();
                });
                if updated.is_err() {
                    return;
                }
            }
        })
        .detach();
    }
}

fn finished_state(outcome: Result<PathBuf, String>) -> DownloadState {
    match outcome {
        Ok(path) => DownloadState::Saved(path),
        Err(reason) => DownloadState::Failed(reason),
    }
}

async fn save_download(
    engine: &crate::backend::Engine,
    download: RecapDownload,
    occurrence: &Occurrence,
    details: &RecordingDetails,
    target: PathBuf,
    events: &tokio::sync::mpsc::UnboundedSender<SaveEvent>,
) -> Result<PathBuf, String> {
    match download {
        RecapDownload::Transcript(format) => {
            let bytes = Recap::new(engine.remote().session())
                .transcript_file(details, format)
                .await
                .map_err(|error| short_error(&error))?;
            std::fs::write(&target, bytes).map_err(|error| short_error(&error))?;
        }
        RecapDownload::Recording => {
            let mut file = std::fs::File::create(&target).map_err(|error| short_error(&error))?;
            let progress = |percent| {
                let _ = events.send(SaveEvent::Progress(percent));
            };
            let result = engine
                .download_file(
                    &occurrence.recording_url,
                    |bytes: &[u8]| file.write_all(bytes),
                    progress,
                )
                .await;
            if let Err(error) = result {
                drop(file);
                let _ = std::fs::remove_file(&target);
                return Err(short_error(&error));
            }
        }
    }
    Ok(target)
}

/// Expiry from the last open, so the recording lines have their final text in the first frame.
fn cached_expiry(state: &AppState, conversation_id: &str) -> HashMap<String, DateTime<Utc>> {
    state
        .store
        .meta(&format!("{EXPIRY_CACHE_PREFIX}{conversation_id}"))
        .ok()
        .flatten()
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default()
}

fn expiry_days(
    expiry: &HashMap<String, DateTime<Utc>>,
    now: DateTime<Utc>,
) -> HashMap<String, i64> {
    expiry
        .iter()
        .map(|(message_id, expires_at)| (message_id.clone(), days_until_expiry(*expires_at, now)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{Listed, MAX_LISTED_CHATS};

    #[test]
    fn scrolling_to_a_fourth_recording_loads_only_its_own_summary_once() {
        use super::{Load, RecapState, Utc, demo_recap};
        let mut items = demo_recap::occurrences(demo_recap::DEMO_RECAP_CHAT, Utc::now());
        let mut older = items[0].clone();
        older.message_id = "older".into();
        let mut state = RecapState::default();
        state
            .requested
            .extend(items.iter().map(|item| item.message_id.clone()));
        items.push(older.clone());
        state.listing = Load::Ready(items);
        state.loading_summaries = true;
        assert!(state.unrequested_occurrence("older").is_none());
        state.loading_summaries = false;
        assert_eq!(state.unrequested_occurrence("older"), Some(&older));
        assert!(state.unrequested_occurrence("different").is_none());
        state.requested.insert(older.message_id);
        assert!(state.unrequested_occurrence("older").is_none());
    }

    #[test]
    fn transcript_metadata_survives_missing_turns_and_counts_unique_speakers() {
        let now = super::Utc::now();
        let occurrence =
            super::demo_recap::occurrences(super::demo_recap::DEMO_RECAP_CHAT, now).remove(0);
        let mut details = super::demo_recap::details(&occurrence, now);
        details.transcript_id = Some("test".into());
        details.duration_seconds = Some(38);
        let empty = super::recording_summary(&details, &[]);
        assert!(empty.transcript);
        assert_eq!(empty.speakers, None);
        details.transcript_id = None;
        details.item_url =
            "https://eu.asyncgw.teams.microsoft.com/v1/objects/id/views/transcript".into();
        assert!(!super::recording_summary(&details, &[]).transcript);
        details.ams_transcript = Some(details.item_url.clone());
        assert!(super::recording_summary(&details, &[]).transcript);
        let turns = ["Demo", " demo ", ""].map(|speaker| super::TranscriptTurn {
            speaker: speaker.into(),
            start_seconds: 0.,
            end_seconds: 1.,
            text: String::new(),
        });
        let summary = super::recording_summary(&details, &turns);
        assert_eq!(summary.speakers, Some(1));
        assert_eq!(summary.duration_seconds, Some(38));
    }

    #[test]
    fn recurring_meeting_uses_the_clicked_recording_and_never_defaults_a_pending_card() {
        use super::{RecapCard, Utc, demo_recap, occurrence_index};
        let now = Utc::now();
        let mut list = demo_recap::occurrences(demo_recap::DEMO_RECAP_CHAT, now);
        let mut card = RecapCard {
            title: String::new(),
            date_line: String::new(),
            call_id: "call".into(),
            started_at: now,
            ended_at: now,
            recording: None,
            recording_failed: false,
            transcript: false,
            speakers: None,
            files: vec![],
        };
        assert_eq!(occurrence_index(&card, &list), None);
        list[1].call_id = Some(card.call_id.clone());
        assert_eq!(occurrence_index(&card, &list), Some(1));
        card.recording = Some(crate::rows::RecordingCard {
            message_id: list[2].message_id.clone(),
            url: Some(list[1].recording_url.clone()),
            duration: None,
            thumbnail: None,
            expires_in_days: None,
        });
        assert_eq!(occurrence_index(&card, &list), Some(2));
        card.recording.as_mut().unwrap().url =
            Some("https://example.sharepoint.com/recording".into());
        assert_eq!(
            super::saved_occurrence(&card).unwrap().message_id,
            list[2].message_id
        );
        card.recording.as_mut().unwrap().url =
            Some("https://example.sharepoint.com.invalid/recording".into());
        assert!(super::saved_occurrence(&card).is_none());
        card.recording.as_mut().unwrap().url = Some(list[1].recording_url.clone());
        card.recording.as_mut().unwrap().message_id.clear();
        assert_eq!(occurrence_index(&card, &list), Some(1));
    }

    #[test]
    fn the_listing_cache_keeps_the_chats_listed_last() {
        let mut listed = Listed::default();
        for index in 0..=MAX_LISTED_CHATS {
            listed.insert(format!("chat-{index}"), index);
        }
        assert_eq!(listed.entries.len(), MAX_LISTED_CHATS);
        assert_eq!(listed.get("chat-0"), None);
        assert_eq!(listed.get("chat-1"), Some(&1));

        // Listing a chat again makes it the newest entry, so it outlives the ones listed before.
        listed.insert("chat-1".to_owned(), 100);
        listed.insert("another".to_owned(), 0);
        assert_eq!(listed.entries.len(), MAX_LISTED_CHATS);
        assert_eq!(listed.get("chat-1"), Some(&100));
        assert_eq!(listed.get("chat-2"), None);
    }
}
