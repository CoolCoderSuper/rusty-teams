use std::sync::Arc;

use app_desktop::status_choice::after;
pub use app_desktop::{
    status_choice::STATUS_CHOICES, status_choice::STATUS_DURATIONS, status_choice::StatusDuration,
    status_choice::choice_label, status_choice::end_of_day, status_choice::end_of_week,
    status_choice::state_label,
};
use chrono::{DateTime, Datelike, Duration, TimeZone, Utc};
use gpui_kit::*;
use teams_core::{
    ForcedAvailability, ForcedKind, PresenceStatus, StatusNote, WorkLocation, WorkLocationKind,
    WorkLocationSource,
};

use crate::app_state::{AppEvent, AppState};
use crate::backend::Engine;
use crate::data::{PresenceKind, shown_presence};
use crate::local_change::LocalChange;

pub const NOTE_LIMIT: usize = 280;
pub const NOTE_DURATIONS: [NoteDuration; 5] = [
    NoteDuration::Never,
    NoteDuration::OneHour,
    NoteDuration::FourHours,
    NoteDuration::Today,
    NoteDuration::ThisWeek,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoteDuration {
    Never,
    OneHour,
    FourHours,
    Today,
    ThisWeek,
}

impl NoteDuration {
    pub const DEFAULT: NoteDuration = NoteDuration::Today;

    pub fn label(self) -> String {
        match self {
            NoteDuration::Never => app_base::ui_locale::tr("status.duration_never"),
            NoteDuration::OneHour => app_base::ui_locale::tr("status.duration_1_hour"),
            NoteDuration::FourHours => app_base::ui_locale::tr("status.duration_4_hours"),
            NoteDuration::Today => app_base::ui_locale::tr("status.duration_today"),
            NoteDuration::ThisWeek => app_base::ui_locale::tr("status.duration_this_week"),
        }
    }

    pub fn expires_at<Zone: TimeZone>(self, now: DateTime<Zone>) -> Option<DateTime<Utc>> {
        match self {
            NoteDuration::Never => None,
            NoteDuration::OneHour => Some(after(&now, Duration::hours(1))),
            NoteDuration::FourHours => Some(after(&now, Duration::hours(4))),
            NoteDuration::Today => Some(end_of_day(&now)),
            NoteDuration::ThisWeek => Some(end_of_week(&now)),
        }
    }
}

pub fn presence_kind_for(kind: ForcedKind) -> PresenceKind {
    match kind {
        ForcedKind::Available => PresenceKind::Available,
        ForcedKind::Busy => PresenceKind::Busy,
        ForcedKind::DoNotDisturb => PresenceKind::DoNotDisturb,
        ForcedKind::BeRightBack | ForcedKind::Away => PresenceKind::Away,
        ForcedKind::Offline => PresenceKind::Offline,
    }
}

pub fn until_label<Zone: TimeZone>(expires_at: DateTime<Utc>, now: &DateTime<Zone>) -> String
where
    Zone::Offset: std::fmt::Display,
{
    let local = expires_at.with_timezone(&now.timezone());
    let clock = app_base::format::clock_label(&local);
    let time = if local.date_naive() == now.date_naive() {
        clock
    } else {
        let weekday =
            app_base::format::weekday_name(local.weekday(), app_base::format::WeekdayWidth::Short);
        format!("{weekday} {clock}")
    };
    app_base::ui_locale::tr_with("regional.until", &[("time", &time)])
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateSummary {
    pub label: String,
    pub presence: PresenceKind,
    pub until: Option<String>,
}

pub fn state_summary<Zone: TimeZone>(
    status: &PresenceStatus,
    live: PresenceKind,
    now: &DateTime<Zone>,
) -> StateSummary
where
    Zone::Offset: std::fmt::Display,
{
    match status.forced {
        Some(forced) => {
            let presence = presence_kind_for(forced.kind).with_out_of_office(status.out_of_office);
            let label = if status.out_of_office {
                presence.label()
            } else {
                state_label(forced.kind)
            };
            StateSummary {
                label,
                presence,
                until: forced
                    .expires_at
                    .map(|expires_at| until_label(expires_at, now)),
            }
        }
        None => StateSummary {
            label: match live.label().as_str() {
                "" => app_base::ui_locale::tr("status.set_status"),
                label => label.to_owned(),
            },
            presence: live,
            until: None,
        },
    }
}

pub fn duration_target(status: &PresenceStatus) -> Option<ForcedKind> {
    status
        .forced
        .map(|forced| forced.kind)
        .filter(|kind| *kind != ForcedKind::Available)
}

pub fn with_forced(status: &PresenceStatus, forced: Option<ForcedAvailability>) -> PresenceStatus {
    let availability = match forced {
        Some(forced) => forced.kind.code().to_owned(),
        None => status.availability.clone(),
    };
    PresenceStatus {
        availability,
        forced,
        ..status.clone()
    }
}

pub fn with_note(status: &PresenceStatus, note: Option<StatusNote>) -> PresenceStatus {
    PresenceStatus {
        note,
        ..status.clone()
    }
}

pub fn work_location_label(location: Option<WorkLocation>) -> String {
    match location {
        None => app_base::ui_locale::tr("state.work_location.set"),
        Some(WorkLocation {
            kind: WorkLocationKind::Office,
            source: WorkLocationSource::Set,
        }) => app_base::ui_locale::tr("state.work_location.office"),
        Some(WorkLocation {
            kind: WorkLocationKind::Office,
            source: WorkLocationSource::Scheduled,
        }) => app_base::ui_locale::tr("state.work_location.office_planned"),
        Some(WorkLocation {
            kind: WorkLocationKind::Office,
            source: WorkLocationSource::Verified,
        }) => app_base::ui_locale::tr("state.work_location.office_checked_in"),
        Some(WorkLocation {
            kind: WorkLocationKind::Remote,
            source: WorkLocationSource::Scheduled,
        }) => app_base::ui_locale::tr("state.work_location.remote_planned"),
        Some(WorkLocation {
            kind: WorkLocationKind::Remote,
            ..
        }) => app_base::ui_locale::tr("state.work_location.remote"),
    }
}

pub fn with_work_location(
    status: &PresenceStatus,
    work_location: Option<WorkLocation>,
) -> PresenceStatus {
    PresenceStatus {
        work_location,
        ..status.clone()
    }
}

pub fn demo_status() -> PresenceStatus {
    PresenceStatus {
        availability: "Available".to_owned(),
        ..PresenceStatus::default()
    }
}

#[derive(Clone)]
struct ShownAvailability {
    forced: Option<ForcedAvailability>,
    availability: String,
    /// The colour of the own picture, for when the status was never read.
    picture: PresenceKind,
}

impl ShownAvailability {
    fn of(status: &PresenceStatus) -> Self {
        ShownAvailability {
            forced: status.forced,
            availability: status.availability.clone(),
            picture: PresenceKind::Unknown,
        }
    }

    fn kind(&self) -> Option<ForcedKind> {
        self.forced.map(|forced| forced.kind)
    }
}

/// The changes of the own status that are on their way to Teams. Each part is saved on its own, so
/// one that fails leaves the others alone.
#[derive(Default)]
pub(crate) struct StatusChanges {
    availability: LocalChange<ShownAvailability>,
    note: LocalChange<Option<StatusNote>>,
    work_location: LocalChange<Option<WorkLocation>>,
}

/// Clearing the location set for today brings back the planned one.
fn is_planned_after_clearing(chosen: Option<WorkLocation>, read: Option<WorkLocation>) -> bool {
    chosen.is_none() && read.is_some_and(|read| read.source != WorkLocationSource::Set)
}

impl StatusChanges {
    /// Puts what was chosen here over what Teams has, until Teams has answered.
    fn read(&mut self, status: &mut PresenceStatus) {
        let read = ShownAvailability::of(status);
        if let Some(chosen) = self.availability.newest()
            && chosen.kind() != read.kind()
        {
            status.forced = chosen.forced;
            status.availability = chosen.availability.clone();
        }
        self.availability.read(read);
        let note = status.note.clone();
        if let Some(chosen) = self.note.newest() {
            status.note = chosen.clone();
        }
        self.note.read(note);
        let work_location = status.work_location;
        if let Some(chosen) = self.work_location.newest()
            && !is_planned_after_clearing(*chosen, work_location)
        {
            status.work_location = *chosen;
        }
        self.work_location.read(work_location);
    }
}

/// The live connection of a personal account, and the one its own status is followed on.
#[derive(Default)]
pub(crate) struct PersonalPresence {
    pub(crate) endpoint: Option<chatsvc::TrouterEndpoint>,
    followed: Option<chatsvc::TrouterEndpoint>,
}

impl PersonalPresence {
    fn endpoint_id(&self) -> Option<String> {
        self.endpoint
            .as_ref()
            .map(|endpoint| endpoint.endpoint_id.clone())
    }

    /// The connection to follow on, once for each.
    fn unfollowed(&mut self) -> Option<chatsvc::TrouterEndpoint> {
        if self.endpoint == self.followed {
            return None;
        }
        self.followed = self.endpoint.clone();
        self.endpoint.clone()
    }
}

impl AppState {
    pub fn own_presence_kind(&self) -> PresenceKind {
        match &self.directory.me {
            Some(me) => self.directory.presence_of(&me.user_id).kind(),
            None => PresenceKind::Unknown,
        }
    }

    pub fn set_status_menu_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.status_menu_open != open {
            self.status_menu_open = open;
            self.changed(cx);
        }
    }

    pub fn request_status_message(&mut self, cx: &mut Context<Self>) {
        self.status_message_request = true;
        cx.emit(AppEvent::StatusMessage);
        cx.notify();
    }

    pub fn take_status_message_request(&mut self) -> bool {
        std::mem::take(&mut self.status_message_request)
    }

    pub fn refresh_own_status(&mut self, cx: &mut Context<Self>) {
        if self.personal_session.is_some() {
            return self.refresh_personal_status(cx);
        }
        let Some(engine) = self.engine.clone().filter(|_| !self.mode.demo) else {
            return;
        };
        drop(crate::runtime::spawn(async move {
            engine.refresh_own_status().await
        }));
        self.changed(cx);
    }

    pub fn apply_own_status(&mut self, mut status: PresenceStatus, cx: &mut Context<Self>) {
        self.status_changes.read(&mut status);
        let now = Utc::now();
        let new_server = (status.out_of_office, status.out_of_office_note.clone());
        let can_refresh =
            !self.mode.demo && self.engine.is_some() && self.mode.capabilities().work_presence;
        let (server_changed, cache_conflicts) = if self.out_of_office_saving {
            (false, false)
        } else {
            crate::out_of_office::should_invalidate_mailbox_on_server_change(
                self.server_out_of_office.as_ref(),
                &new_server,
                self.out_of_office.as_ref(),
                now,
            )
        };
        self.server_out_of_office = Some(new_server.clone());
        if cache_conflicts {
            self.out_of_office = None;
            self.out_of_office_snapshot = None;
            self.out_of_office_timer_target = None;
            self.out_of_office_timer = None;
            self.out_of_office_applied_seq = self.out_of_office_read_seq;
        }
        crate::out_of_office::apply_effective_out_of_office(
            &mut status,
            self.out_of_office.as_ref(),
            &new_server,
            now,
        );
        let oof_changed = self.own_status.out_of_office != status.out_of_office;
        self.own_status = status;
        if oof_changed {
            self.sync_own_presence_after_out_of_office();
        }
        if server_changed && can_refresh {
            drop(self.refresh_out_of_office(cx));
        }
        cx.emit(AppEvent::Directory);
        cx.notify();
    }

    pub fn set_own_availability(
        &mut self,
        forced: Option<ForcedAvailability>,
        cx: &mut Context<Self>,
    ) {
        let personal = self
            .personal_session
            .clone()
            .filter(|_| self.engine.is_none() && !self.mode.read_only);
        let engine_or_demo = match &personal {
            Some(_) => None,
            None => match self.own_status_engine(cx) {
                Some(engine_or_demo) => engine_or_demo,
                None => return,
            },
        };
        let before = ShownAvailability {
            picture: self.own_presence_kind(),
            ..ShownAvailability::of(&self.own_status)
        };
        self.own_status = with_forced(&self.own_status, forced);
        if let Some(forced) = forced {
            let kind =
                presence_kind_for(forced.kind).with_out_of_office(self.own_status.out_of_office);
            self.show_own_presence(kind, cx);
        }
        if personal.is_none() && engine_or_demo.is_none() {
            return;
        }
        let wanted = ShownAvailability::of(&self.own_status);
        let mut turn = (self.status_changes.availability).start(before, wanted.clone());
        let endpoint_id = self.personal_presence.endpoint_id();
        self.run_chat_action(
            app_base::ui_locale::tr("state.label.status"),
            async move {
                turn.come().await;
                if let Some(session) = personal {
                    chatsvc::personal::presence_service(&session, endpoint_id)
                        .set_availability(forced.as_ref())
                        .await?;
                }
                match engine_or_demo {
                    Some(engine) => engine.set_own_availability(forced).await,
                    None => Ok(()),
                }
            },
            |state, cx| state.availability_sent(None, cx),
            move |state, cx| {
                state.availability_sent(Some(wanted), cx);
                if state.personal_session.is_some() {
                    state.refresh_own_status(cx);
                }
            },
            cx,
        );
    }

    pub fn set_own_status_note(&mut self, note: Option<StatusNote>, cx: &mut Context<Self>) {
        let Some(engine_or_demo) = self.own_status_engine(cx) else {
            return;
        };
        let before = self.own_status.note.clone();
        self.own_status = with_note(&self.own_status, note.clone());
        cx.emit(AppEvent::Directory);
        cx.notify();
        let Some(engine) = engine_or_demo else {
            return;
        };
        let mut turn = self.status_changes.note.start(before, note.clone());
        let sent = note.clone();
        self.run_chat_action(
            app_base::ui_locale::tr("state.label.status_message"),
            async move {
                turn.come().await;
                engine.set_own_status_note(note).await
            },
            |state, cx| state.note_sent(None, cx),
            move |state, cx| state.note_sent(Some(sent), cx),
            cx,
        );
    }

    /// The colour of the own picture while a status that was chosen here is on its way.
    pub(crate) fn chosen_presence(&self) -> Option<PresenceKind> {
        let forced = self.status_changes.availability.newest()?.forced?;
        Some(presence_kind_for(forced.kind).with_out_of_office(self.own_status.out_of_office))
    }

    fn availability_sent(&mut self, sent: Option<ShownAvailability>, cx: &mut Context<Self>) {
        // What a reset leads to is only known from Teams.
        let read = self.status_changes.availability.saved().cloned();
        let sent = sent.map(|sent| match read {
            Some(read) if sent.forced.is_none() && read.forced.is_none() => read,
            _ => sent,
        });
        if let Some(saved) = self.status_changes.availability.finish(sent) {
            self.own_status.forced = saved.forced;
            self.own_status.availability = saved.availability;
            let kind = if saved.forced.is_none() && self.own_status.availability.is_empty() {
                saved.picture
            } else {
                crate::out_of_office::restored_own_presence_kind(&self.own_status)
                    .with_out_of_office(self.own_status.out_of_office)
            };
            self.show_own_presence(kind, cx);
        }
    }

    fn note_sent(&mut self, sent: Option<Option<StatusNote>>, cx: &mut Context<Self>) {
        if let Some(saved) = self.status_changes.note.finish(sent) {
            self.own_status.note = saved;
            cx.emit(AppEvent::Directory);
            cx.notify();
        }
    }

    fn work_location_sent(&mut self, sent: Option<Option<WorkLocation>>, cx: &mut Context<Self>) {
        let read = self.status_changes.work_location.saved().copied();
        let sent = sent.map(|sent| match read {
            Some(read) if is_planned_after_clearing(sent, read) => read,
            _ => sent,
        });
        if let Some(saved) = self.status_changes.work_location.finish(sent) {
            self.own_status.work_location = saved;
            cx.emit(AppEvent::Directory);
            cx.notify();
        }
    }

    pub fn set_own_work_location(
        &mut self,
        kind: Option<WorkLocationKind>,
        cx: &mut Context<Self>,
    ) {
        let Some(engine_or_demo) = self.own_status_engine(cx) else {
            return;
        };
        let before = self.own_status.work_location;
        let optimistic = kind.map(|kind| WorkLocation {
            kind,
            source: WorkLocationSource::Set,
        });
        self.own_status = with_work_location(&self.own_status, optimistic);
        cx.emit(AppEvent::Directory);
        cx.notify();
        let Some(engine) = engine_or_demo else {
            return;
        };
        let location = kind.map(|kind| (kind, end_of_day(&chrono::Local::now())));
        let mut turn = (self.status_changes.work_location).start(before, optimistic);
        let receiver = crate::runtime::spawn(async move {
            turn.come().await;
            engine.set_own_work_location(location).await
        });
        cx.spawn(async move |this, cx| {
            let succeeded = matches!(receiver.await, Ok(Ok(())));
            this.update(cx, |state, cx| {
                state.work_location_sent(succeeded.then_some(optimistic), cx);
                if succeeded {
                    return;
                }
                state.raise_notice(
                    app_base::ui_locale::tr("status.work_location_failed"),
                    None,
                    cx,
                );
            })
            .ok();
        })
        .detach();
    }

    fn refresh_personal_status(&mut self, cx: &mut Context<Self>) {
        let (Some(session), Some(me)) = (&self.personal_session, &self.directory.me) else {
            return;
        };
        let (session, user_id) = (session.clone(), me.user_id.clone());
        let generation = self.personal_realtime_generation;
        let read = crate::runtime::spawn(async move {
            chatsvc::personal::own_status(&session, &user_id).await
        });
        let log = self.diagnostics.clone();
        cx.spawn(async move |this, cx| {
            let status = match read.await {
                Ok(Ok(status)) => status,
                Ok(Err(error)) => {
                    log.record_debug(format!("personal status not read: {error}"));
                    return;
                }
                Err(_) => return,
            };
            let _ = this.update(cx, |state, cx| {
                if state.personal_realtime_generation != generation {
                    return;
                }
                let availability = teams_core::Availability::from_service(&status.availability);
                let activity = status
                    .activity
                    .as_deref()
                    .and_then(teams_core::Activity::from_service)
                    .filter(|activity| *activity != teams_core::Activity::OutOfOffice);
                let kind = shown_presence(availability, activity, status.out_of_office);
                state.apply_own_status(status, cx);
                if let Some(me) = state.directory.me.clone() {
                    state.directory.set_activity(&me.user_id, activity);
                }
                let kind = state.chosen_presence().unwrap_or(kind);
                state.show_own_presence(kind, cx);
            });
        })
        .detach();
    }

    /// Changes of the own status, also from another device, arrive on the live connection.
    pub(crate) fn follow_personal_status(&mut self, cx: &mut Context<Self>) {
        let (Some(session), Some(me)) = (&self.personal_session, &self.directory.me) else {
            return;
        };
        let Some(endpoint) = self.personal_presence.unfollowed() else {
            return;
        };
        let session = session.clone();
        let mri = chatsvc::personal::mri_for_user_id(&me.user_id);
        let following = crate::runtime::spawn(async move {
            chatsvc::personal::presence_service(&session, None)
                .follow_only(&endpoint, &[mri])
                .await
        });
        let log = self.diagnostics.clone();
        cx.spawn(async move |this, cx| {
            if let Ok(Err(error)) = following.await {
                log.record(format!(
                    "presence: own personal status not followed: {error}"
                ));
            }
            let _ = this.update(cx, |state, cx| state.refresh_own_status(cx));
        })
        .detach();
    }

    fn show_own_presence(&mut self, kind: PresenceKind, cx: &mut Context<Self>) {
        if let Some(me) = self
            .directory
            .me
            .clone()
            .filter(|_| kind != PresenceKind::Unknown)
        {
            self.directory.set_presence(&me.user_id, kind);
        }
        cx.emit(AppEvent::Directory);
        cx.notify();
    }

    fn own_status_engine(&mut self, cx: &mut Context<Self>) -> Option<Option<Arc<Engine>>> {
        if self.mode.read_only {
            self.raise_notice(app_base::ui_locale::tr("state.read_only.status"), None, cx);
            return None;
        }
        match self.engine.clone() {
            Some(engine) => Some(Some(engine)),
            None if self.mode.demo => Some(None),
            None => {
                // How Teams Free writes a status message is not known yet (#984).
                if self.personal_session.is_some() {
                    let text = app_base::ui_locale::tr("notice.personal_status_unavailable");
                    self.raise_notice(text, None, cx);
                }
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use chrono::{DateTime, Duration, FixedOffset, TimeZone, Utc};
    use gpui_kit::{AppContext as _, TestAppContext};
    use teams_core::{
        ForcedAvailability, ForcedKind, PresenceStatus, StatusNote, WorkLocation, WorkLocationKind,
        WorkLocationSource,
    };

    use super::{
        NoteDuration, STATUS_CHOICES, ShownAvailability, StateSummary, StatusDuration,
        choice_label, duration_target, end_of_day, end_of_week, state_summary, until_label,
        with_forced, work_location_label,
    };
    use crate::app_state::{AppState, Mode, test_engine};
    use crate::data::PresenceKind;

    fn zone() -> FixedOffset {
        FixedOffset::east_opt(2 * 3600).unwrap()
    }

    fn local(day: u32, hour: u32, minute: u32) -> DateTime<FixedOffset> {
        zone()
            .with_ymd_and_hms(2026, 10, day, hour, minute, 0)
            .unwrap()
    }

    fn utc(day: u32, hour: u32, minute: u32, second: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 10, day, hour, minute, second)
            .unwrap()
    }

    #[test]
    fn relative_durations_add_to_now() {
        let now = local(9, 14, 0);
        assert_eq!(StatusDuration::HalfHour.expires_at(now), utc(9, 12, 30, 0));
        assert_eq!(StatusDuration::OneHour.expires_at(now), utc(9, 13, 0, 0));
        assert_eq!(StatusDuration::TwoHours.expires_at(now), utc(9, 14, 0, 0));
        assert_eq!(
            NoteDuration::FourHours.expires_at(now),
            Some(utc(9, 16, 0, 0))
        );
        assert_eq!(
            NoteDuration::OneHour.expires_at(now),
            Some(utc(9, 13, 0, 0))
        );
        assert_eq!(NoteDuration::Never.expires_at(now), None);
    }

    #[test]
    fn today_ends_at_local_midnight() {
        let expected = utc(9, 21, 59, 59) + Duration::milliseconds(999);
        assert_eq!(StatusDuration::Today.expires_at(local(9, 14, 0)), expected);
        assert_eq!(
            NoteDuration::Today.expires_at(local(9, 0, 5)),
            Some(expected)
        );
    }

    #[test]
    fn today_uses_the_local_date_not_the_utc_date() {
        let now = local(10, 0, 30);
        let expected = utc(10, 21, 59, 59) + Duration::milliseconds(999);
        assert_eq!(end_of_day(&now), expected);
    }

    #[test]
    fn week_ends_saturday_night_with_sunday_as_first_day() {
        let saturday = utc(10, 21, 59, 59) + Duration::milliseconds(999);
        let friday = local(9, 14, 0);
        assert_eq!(StatusDuration::ThisWeek.expires_at(friday), saturday);
        assert_eq!(end_of_week(&local(10, 8, 0)), saturday);
        assert_eq!(end_of_week(&local(4, 8, 0)), saturday);
        let next_saturday = utc(17, 21, 59, 59) + Duration::milliseconds(999);
        assert_eq!(end_of_week(&local(11, 8, 0)), next_saturday);
    }

    #[test]
    fn until_label_shows_the_time_today_and_the_day_later() {
        let now = local(9, 14, 0);
        assert_eq!(until_label(utc(9, 13, 30, 0), &now), "until 15:30");
        assert_eq!(until_label(utc(10, 13, 30, 0), &now), "until Sat 15:30");
    }

    #[test]
    fn forced_state_wins_over_the_live_presence_in_the_summary() {
        let now = local(9, 14, 0);
        let status = PresenceStatus {
            forced: Some(ForcedAvailability {
                kind: ForcedKind::DoNotDisturb,
                expires_at: Some(utc(9, 13, 30, 0)),
            }),
            ..PresenceStatus::default()
        };
        assert_eq!(
            state_summary(&status, PresenceKind::Available, &now),
            StateSummary {
                label: "Do not disturb".to_owned(),
                presence: PresenceKind::DoNotDisturb,
                until: Some("until 15:30".into()),
            }
        );
        let automatic = state_summary(&PresenceStatus::default(), PresenceKind::Away, &now);
        assert_eq!(automatic.label.as_str(), "Away");
        assert_eq!(automatic.until, None);
        let unknown = state_summary(&PresenceStatus::default(), PresenceKind::Unknown, &now);
        assert_eq!(unknown.label.as_str(), "Set status");
    }

    #[test]
    fn out_of_office_shows_beside_the_availability_in_the_summary() {
        let now = local(9, 14, 0);
        let forced = PresenceStatus {
            forced: Some(ForcedAvailability {
                kind: ForcedKind::Available,
                expires_at: None,
            }),
            out_of_office: true,
            ..PresenceStatus::default()
        };
        assert_eq!(
            state_summary(&forced, PresenceKind::Available, &now),
            StateSummary {
                label: "Available, Out of office".to_owned(),
                presence: PresenceKind::AvailableOutOfOffice,
                until: None,
            }
        );
        let automatic = PresenceStatus {
            out_of_office: true,
            ..PresenceStatus::default()
        };
        assert_eq!(
            state_summary(&automatic, PresenceKind::BusyOutOfOffice, &now),
            StateSummary {
                label: "Busy, Out of office".to_owned(),
                presence: PresenceKind::BusyOutOfOffice,
                until: None,
            }
        );
    }

    #[test]
    fn duration_needs_a_forced_state_other_than_available() {
        let forced = |kind| PresenceStatus {
            forced: Some(ForcedAvailability {
                kind,
                expires_at: None,
            }),
            ..PresenceStatus::default()
        };
        assert_eq!(duration_target(&PresenceStatus::default()), None);
        assert_eq!(duration_target(&forced(ForcedKind::Available)), None);
        assert_eq!(
            duration_target(&forced(ForcedKind::Busy)),
            Some(ForcedKind::Busy)
        );
    }

    #[test]
    fn optimistic_forced_state_sets_availability_and_reset_keeps_it() {
        let busy = ForcedAvailability {
            kind: ForcedKind::Busy,
            expires_at: None,
        };
        let status = with_forced(&PresenceStatus::default(), Some(busy));
        assert_eq!(status.availability, "Busy");
        assert_eq!(status.forced, Some(busy));
        let reset = with_forced(&status, None);
        assert_eq!(reset.availability, "Busy");
        assert_eq!(reset.forced, None);
    }

    #[test]
    fn work_location_labels_follow_teams() {
        let location = |kind, source| Some(WorkLocation { kind, source });
        assert_eq!(work_location_label(None), "Set work location");
        assert_eq!(
            work_location_label(location(WorkLocationKind::Office, WorkLocationSource::Set)),
            "In the office"
        );
        assert_eq!(
            work_location_label(location(
                WorkLocationKind::Office,
                WorkLocationSource::Scheduled
            )),
            "Planned in the office"
        );
        assert_eq!(
            work_location_label(location(WorkLocationKind::Remote, WorkLocationSource::Set)),
            "Working remotely"
        );
    }

    #[test]
    fn labels_follow_the_teams_menu() {
        let labels: Vec<String> = STATUS_CHOICES
            .iter()
            .map(|kind| choice_label(*kind))
            .collect();
        assert_eq!(
            labels,
            [
                "Available",
                "Busy",
                "Do not disturb",
                "Be right back",
                "Appear away",
                "Appear offline"
            ]
        );
        assert_eq!(NoteDuration::DEFAULT, NoteDuration::Today);
    }

    fn busy() -> ForcedAvailability {
        ForcedAvailability {
            kind: ForcedKind::Busy,
            expires_at: None,
        }
    }

    fn note(text: &str) -> StatusNote {
        StatusNote {
            text: text.to_owned(),
            show_when_messaged: false,
            expires_at: None,
            mentions: Vec::new(),
        }
    }

    #[gpui_kit::test]
    fn a_status_that_fails_leaves_a_newer_note_alone(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(store::Store::open_in_memory().unwrap());
        let engine = test_engine(store.clone());
        let app = cx.new(|_| AppState::new(store, Mode::default()));
        app.update(cx, |state, cx| {
            state.engine = Some(engine);
            state.set_own_availability(Some(busy()), cx);
            state.set_own_status_note(Some(note("Lunch")), cx);
            state.availability_sent(None, cx);
            assert_eq!(state.own_status.forced, None);
            assert_eq!(state.own_status.note, Some(note("Lunch")));
        });
    }

    #[gpui_kit::test]
    fn the_answer_to_the_first_status_does_not_hide_the_second(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(store::Store::open_in_memory().unwrap());
        let engine = test_engine(store.clone());
        let app = cx.new(|_| AppState::new(store, Mode::default()));
        app.update(cx, |state, cx| {
            state.engine = Some(engine);
            let away = ForcedAvailability {
                kind: ForcedKind::Away,
                expires_at: None,
            };
            state.set_own_availability(Some(busy()), cx);
            let first = ShownAvailability::of(&state.own_status);
            state.set_own_availability(Some(away), cx);
            state.set_own_status_note(Some(note("Lunch")), cx);
            let on_teams = with_forced(&PresenceStatus::default(), Some(busy()));
            state.availability_sent(Some(first), cx);
            state.apply_own_status(on_teams, cx);
            assert_eq!(state.own_status.forced, Some(away));
            assert_eq!(state.own_status.note, Some(note("Lunch")));
            assert_eq!(state.chosen_presence(), Some(PresenceKind::Away));
            state.availability_sent(None, cx);
            assert_eq!(state.own_status.forced, Some(busy()));
        });
    }

    #[gpui_kit::test]
    fn a_failure_after_a_reset_goes_back_to_what_the_reset_led_to(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(store::Store::open_in_memory().unwrap());
        let engine = test_engine(store.clone());
        let app = cx.new(|_| AppState::new(store, Mode::default()));
        app.update(cx, |state, cx| {
            state.engine = Some(engine);
            state.own_status = with_forced(&PresenceStatus::default(), Some(busy()));
            state.set_own_availability(None, cx);
            let reset = ShownAvailability::of(&state.own_status);
            state.set_own_availability(Some(busy()), cx);
            state.apply_own_status(super::demo_status(), cx);
            state.availability_sent(Some(reset), cx);
            state.availability_sent(None, cx);
            assert_eq!(state.own_status, super::demo_status());
        });
    }

    #[gpui_kit::test]
    fn the_own_picture_follows_what_was_chosen_and_goes_back(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(store::Store::open_in_memory().unwrap());
        let engine = test_engine(store.clone());
        let app = cx.new(|_| AppState::new(store, Mode::default()));
        app.update(cx, |state, cx| {
            state.engine = Some(engine);
            state.directory.me = Some(crate::data::Person {
                user_id: "me".into(),
                display_name: "Me".into(),
            });
            state
                .directory
                .set_presence("me", PresenceKind::DoNotDisturb);
            state.set_own_availability(Some(busy()), cx);
            assert_eq!(state.own_presence_kind(), PresenceKind::Busy);
            state.availability_sent(None, cx);
            assert_eq!(state.own_presence_kind(), PresenceKind::DoNotDisturb);

            state.own_status = super::demo_status();
            state.set_own_availability(Some(busy()), cx);
            state.availability_sent(None, cx);
            assert_eq!(state.own_presence_kind(), PresenceKind::Available);
        });
    }

    #[gpui_kit::test]
    fn clearing_the_work_location_shows_the_planned_one(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(store::Store::open_in_memory().unwrap());
        let engine = test_engine(store.clone());
        let app = cx.new(|_| AppState::new(store, Mode::default()));
        app.update(cx, |state, cx| {
            state.engine = Some(engine);
            let planned = Some(WorkLocation {
                kind: WorkLocationKind::Office,
                source: WorkLocationSource::Scheduled,
            });
            state.set_own_work_location(None, cx);
            state.set_own_work_location(Some(WorkLocationKind::Remote), cx);
            state.apply_own_status(
                PresenceStatus {
                    work_location: planned,
                    ..super::demo_status()
                },
                cx,
            );
            assert_ne!(state.own_status.work_location, planned);
            state.work_location_sent(Some(None), cx);
            state.work_location_sent(None, cx);
            assert_eq!(state.own_status.work_location, planned);
        });
    }

    #[gpui_kit::test]
    fn every_change_waits_for_the_one_before(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        cx.update(gpui_kit::init);
        let store = Arc::new(store::Store::open_in_memory().unwrap());
        let engine = crate::app_state::failing_test_engine(store.clone());
        let app = cx.new(|_| AppState::new(store, Mode::default()));
        let on_their_way = |state: &AppState| {
            let changes = &state.status_changes;
            [
                changes.availability.newest().is_some(),
                changes.note.newest().is_some(),
                changes.work_location.newest().is_some(),
            ]
        };
        let turns = app.update(cx, |state, cx| {
            state.engine = Some(engine);
            let shown = ShownAvailability::of(&state.own_status);
            let changes = &mut state.status_changes;
            let turns = (
                changes.availability.start(shown.clone(), shown.clone()),
                changes.note.start(None, None),
                changes.work_location.start(None, None),
            );
            state.set_own_availability(Some(busy()), cx);
            state.set_own_status_note(Some(note("Lunch")), cx);
            state.set_own_work_location(Some(WorkLocationKind::Remote), cx);
            state.availability_sent(Some(shown), cx);
            state.note_sent(Some(None), cx);
            state.work_location_sent(Some(None), cx);
            turns
        });
        std::thread::sleep(std::time::Duration::from_millis(200));
        cx.run_until_parked();
        assert_eq!(app.read_with(cx, |state, _| on_their_way(state)), [true; 3]);
        drop(turns);
        let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while app.read_with(cx, |state, _| on_their_way(state)) != [false; 3] {
            assert!(std::time::Instant::now() < end, "a change never went out");
            cx.run_until_parked();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
}
