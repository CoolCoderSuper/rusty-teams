use app_ui_kit::list_cursor::TabStop as _;
use app_ui_kit::spoken::{SpokenControl as _, joined, read_news};
use chrono::{DateTime, Local, Utc};
use gpui_kit::component::time_field::{TimeField, TimeFieldState};
use gpui_kit::component::{h_flex, tooltip::Tooltip, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use teams_core::NOTES_CHAT_ID;

use super::drafts::stored_draft_key;
use super::{Composer, ComposerEvent};
use crate::i18n::tr;
use crate::schedule_time::{
    CustomDates, Preset, PresetKind, ScheduleError, custom_time, presets, validate,
};
use crate::theme::{self, ElevatedSurface as _};
use crate::views::attachment_tray::Destination;
use crate::views::widgets::{symbol, time_field};

const MENU_WIDTH: f32 = 190.;
const PICKER_WIDTH: f32 = 300.;
const ROW_HEIGHT: f32 = 32.;
const ICON_SIZE: f32 = 18.;
const DISABLED_OPACITY: f32 = 0.4;
const TIME_FIELD_WIDTH: f32 = 110.;
const BAD_TIME: &str = "composer.schedule.bad_time";

pub(super) enum Stage {
    Menu,
    Picker,
}

pub(super) struct CustomForm {
    dates: CustomDates,
    time_field: Entity<TimeFieldState>,
    _edits: Subscription,
}

pub(super) struct SchedulePopover {
    stage: Stage,
    presets: Vec<Preset>,
    custom: Option<CustomForm>,
}

fn preset_glyph(kind: PresetKind) -> &'static str {
    match kind {
        PresetKind::LaterToday => "schedule",
        PresetKind::TomorrowMorning => "wb_sunny",
        PresetKind::MondayMorning => "work",
    }
}

fn schedule_rows() -> Stateful<Div> {
    v_flex().id("schedule-rows").role(Role::Menu)
}

fn menu_row(id: ElementId, name: String) -> Stateful<Div> {
    h_flex()
        .id(id)
        .role(Role::MenuItem)
        .aria_label(name)
        .h(px(ROW_HEIGHT))
        .flex_none()
        .px(px(10.))
        .gap(px(10.))
        .items_center()
        .rounded(px(6.))
        .text_size(theme::text_label())
        .text_color(theme::text())
        .cursor_pointer()
        .hover(|row| row.bg(theme::popup_hover()))
        .tab_stop_with_ring_inside()
}

/// The text, the quotes with the app cards, and the files, to tell whether the user changed
/// something meanwhile.
pub(super) type ScheduledContent = (String, Vec<String>, Vec<String>);

pub(super) fn scheduled_content(outgoing: &crate::outgoing::Outgoing) -> ScheduledContent {
    let quoted = (outgoing.replies.iter()).map(|reply| reply.message_id.clone());
    let files = (outgoing.files.iter()).map(|file| file.reference.attachment_id.clone());
    let cards = outgoing.cards.iter().map(|card| card.id.clone());
    (
        outgoing.html(),
        quoted.chain(cards).collect(),
        files.collect(),
    )
}

impl Composer {
    pub(super) fn schedule_blocker(&self, cx: &App) -> Option<String> {
        let state = self.app.read(cx);
        let conversation_id = self.conversation_id.as_deref().unwrap_or_default();
        let outgoing = self.compose(cx);
        if state.mode.read_only && !state.mode.demo {
            Some(tr("composer.schedule.blocked_read_only"))
        } else if conversation_id == NOTES_CHAT_ID {
            Some(tr("composer.schedule.blocked_notes"))
        } else if conversation_id.is_empty() {
            Some(tr("composer.schedule.blocked_new_chat"))
        } else if self.writes_in_chat_thread(cx) {
            Some(tr("composer.schedule.blocked_chat_thread"))
        } else if !outgoing.cross_post_channels.is_empty() {
            Some(tr("cross_post.not_scheduled"))
        } else if self.editing.is_some() {
            Some(tr("composer.schedule.blocked_editing"))
        } else if self.tray.blocks_send() {
            Some(tr("composer.schedule.blocked_upload"))
        } else if self.current_draft(cx).is_blank() && !outgoing.has_attachments() {
            Some(tr("composer.schedule.blocked_blank"))
        } else {
            None
        }
    }

    fn writes_in_chat_thread(&self, cx: &App) -> bool {
        self.draft_thread.is_some() && self.destination(cx) != Destination::Channel
    }

    pub(super) fn open_schedule_menu(&mut self, cx: &mut Context<Self>) {
        self.close_menus_with_keys();
        self.schedule = Some(SchedulePopover {
            stage: Stage::Menu,
            presets: Vec::new(),
            custom: None,
        });
        self.menu_keys.take_keyboard();
        cx.notify();
    }

    pub(super) fn open_schedule_picker(&mut self, cx: &mut Context<Self>) {
        if self.schedule_blocker(cx).is_some() || self.scheduling.is_some() {
            self.open_schedule_menu(cx);
            return;
        }
        self.close_menus_with_keys();
        self.schedule = Some(SchedulePopover {
            stage: Stage::Picker,
            presets: presets(Local::now()),
            custom: None,
        });
        self.menu_keys.take_keyboard();
        cx.notify();
    }

    pub(super) fn close_schedule(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.schedule.take().is_some() {
            self.focus(window, cx);
            cx.notify();
        }
    }

    pub(super) fn schedule_preset(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(preset) = self
            .schedule
            .as_ref()
            .and_then(|popover| popover.presets.get(index))
        else {
            return;
        };
        let at = preset.at;
        if validate(at, Local::now()).is_err() {
            if let Some(popover) = self.schedule.as_mut() {
                popover.presets = presets(Local::now());
            }
            cx.notify();
            return;
        }
        self.schedule_at(at, window, cx);
    }

    fn expand_custom(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The day and the time chosen so far stay.
        if let Some(form) = (self.schedule.as_ref()).and_then(|popover| popover.custom.as_ref()) {
            let time_field = form.time_field.clone();
            return time_field.update(cx, |field, cx| field.focus(window, cx));
        }
        let (dates, time) = CustomDates::new(Local::now());
        let time_field = time_field(time, window, cx);
        time_field.update(cx, |field, cx| field.focus(window, cx));
        let edits = cx.observe(&time_field, |_, _, cx| cx.notify());
        if let Some(popover) = self.schedule.as_mut() {
            popover.custom = Some(CustomForm {
                dates,
                time_field,
                _edits: edits,
            });
        }
        cx.notify();
    }

    #[cfg(test)]
    pub(super) fn chosen_day(&self) -> Option<chrono::NaiveDate> {
        Some(self.schedule.as_ref()?.custom.as_ref()?.dates.selected)
    }

    fn custom_choice(&self, cx: &App) -> Result<DateTime<Local>, String> {
        let custom = self
            .schedule
            .as_ref()
            .and_then(|popover| popover.custom.as_ref())
            .ok_or_else(|| tr(BAD_TIME))?;
        let now = Local::now();
        let at = custom_time(custom.dates.selected, custom.time_field.read(cx).time())
            .ok_or_else(|| tr(BAD_TIME))?;
        validate(at, now).map_err(ScheduleError::message)?;
        Ok(at)
    }

    fn confirm_custom(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Ok(at) = self.custom_choice(cx) {
            self.schedule_at(at, window, cx);
        }
    }

    pub(super) fn schedule_at(
        &mut self,
        at: DateTime<Local>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.scheduling.is_some() || self.schedule_blocker(cx).is_some() {
            return;
        }
        if self.files_refused(cx) && self.drop_refused_files(cx) {
            cx.notify();
            return;
        }
        let suggested = self.suggested_send_time(cx).filter(|time| *time != at);
        self.put_suggestion_away(suggested, cx);
        self.scheduled_importance =
            std::mem::replace(&mut self.importance, store::MessageImportance::Normal);
        // As in Teams, a time takes back "thread and channel".
        self.share_in_main = false;
        let outgoing = self.compose(cx);
        self.scheduling = Some(scheduled_content(&outgoing));
        self.scheduled_files = self.tray.hand_over_files();
        self.scheduling_for = self.conversation_id.clone();
        self.scheduling_thread = self.draft_thread.clone();
        self.close_schedule(window, cx);
        cx.emit(ComposerEvent::Schedule {
            outgoing: Box::new(outgoing),
            send_at: at.with_timezone(&Utc),
        });
    }

    pub fn finish_schedule(
        &mut self,
        conversation_id: &str,
        recovered: Option<&teams_core::RecoveredChat>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let scheduled = self.scheduling.take();
        self.scheduled_files.clear();
        let thread_root = self.scheduling_thread.take();
        // Completion can arrive before the chat redirect.
        let conversation_id = if let Some(chat) = recovered {
            self.rekey_conversation(
                conversation_id,
                &chat.conversation_id,
                chat.kept_target_draft,
                cx,
            );
            chat.conversation_id.as_str()
        } else {
            conversation_id
        };
        if !self.is_in(conversation_id, thread_root.as_deref()) {
            if let Some((_, _, files)) = &scheduled {
                let place = stored_draft_key(conversation_id, thread_root.as_deref());
                self.draft_tray().forget_sent(&place, files);
            }
            if recovered.is_some_and(|chat| chat.kept_target_draft) {
                return;
            }
            let key = stored_draft_key(conversation_id, thread_root.as_deref());
            // Text typed after scheduling is a new draft.
            if !scheduled.is_some_and(|scheduled| self.stored_draft_is(&key, &scheduled, cx)) {
                return;
            }
            self.app.read(cx).store.delete_draft(&key).ok();
            self.app
                .update(cx, |state, cx| state.refresh_local_previews(cx));
            return;
        }
        // What the user changed meanwhile stays.
        if scheduled != Some(scheduled_content(&self.compose(cx))) {
            return;
        }
        self.load_draft(
            teams_core::Draft::default(),
            gpui_kit::component::input::InputContent::new(""),
            window,
            cx,
        );
        self.mention_inputs.clear();
        self.tray.clear();
        self.clear_stored_draft(cx);
        self.replies.clear();
        self.app_cards.clear();
        self.reset_delivery();
        self.close_popup();
        if self.preserve_stored_draft.is_some() {
            self.load_stored_draft(window, cx);
        }
        cx.notify();
    }

    pub fn fail_schedule(&mut self, cx: &mut Context<Self>) {
        self.scheduling = None;
        let files = std::mem::take(&mut self.scheduled_files);
        self.tray.take_back_files(files);
        let importance = std::mem::replace(
            &mut self.scheduled_importance,
            store::MessageImportance::Normal,
        );
        let thread_root = self.scheduling_thread.take();
        // Another chat can be open by now, and the user can have chosen again meanwhile.
        let same_place = (self.scheduling_for.as_deref())
            .is_some_and(|chat_id| self.is_in(chat_id, thread_root.as_deref()));
        let current = match &mut self.draft_before_edit {
            // The box shows a sent message that is being edited, the draft waits.
            Some((draft, ..)) => &mut draft.importance,
            None => &mut self.importance,
        };
        if same_place
            && *current == store::MessageImportance::Normal
            && importance != store::MessageImportance::Normal
        {
            *current = importance;
            if self.draft_before_edit.is_none() {
                self.schedule_draft_save(cx);
            }
        }
        cx.notify();
    }

    pub(super) fn render_schedule(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let popover = self.schedule.as_ref()?;
        let body = match popover.stage {
            Stage::Menu => v_flex().child(self.render_schedule_menu(cx)),
            Stage::Picker => self.render_schedule_picker(popover, cx),
        };
        Some(
            v_flex()
                .id("schedule-popover")
                .map(|menu| {
                    self.with_menu_keys(
                        menu,
                        |this, window, cx| this.close_schedule(window, cx),
                        cx,
                    )
                })
                .map(|menu| self.beside_the_box(menu))
                .w(px(match popover.stage {
                    Stage::Menu => MENU_WIDTH,
                    Stage::Picker => PICKER_WIDTH,
                }))
                .p(px(4.))
                .rounded(px(10.))
                .flyout_surface()
                .occlude()
                .on_mouse_down_out(
                    cx.listener(|this, _, window, cx| this.close_schedule(window, cx)),
                )
                .child(body)
                .into_any_element(),
        )
    }

    fn render_schedule_menu(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let blocker = self.schedule_blocker(cx);
        let row = menu_row("schedule-send-entry".into(), tr("composer.schedule.send"))
            .child(symbol("schedule_send", ICON_SIZE, theme::text_soft()))
            .child(tr("composer.schedule.send"));
        let row = match blocker {
            // The keyboard gets here as well: it is the only row, and its reason is read.
            Some(reason) => row
                .aria_label(joined([tr("composer.schedule.send"), reason.clone()]))
                .aria_disabled(true)
                .opacity(DISABLED_OPACITY)
                .cursor_default()
                .tooltip(move |window, cx| Tooltip::new(reason.clone()).build(window, cx)),
            None => row.on_click(cx.listener(|this, _, _, cx| this.open_schedule_picker(cx))),
        };
        schedule_rows().child(row)
    }

    fn render_schedule_picker(&self, popover: &SchedulePopover, cx: &mut Context<Self>) -> Div {
        let mut list = schedule_rows().aria_label(tr("composer.schedule.send"));
        for (index, preset) in popover.presets.iter().enumerate() {
            list = list.child(
                menu_row(
                    ElementId::Name(format!("schedule-preset-{index}").into()),
                    joined([preset.label.clone(), preset.time_label.clone()]),
                )
                .child(symbol(
                    preset_glyph(preset.kind),
                    ICON_SIZE,
                    theme::text_soft(),
                ))
                .child(div().flex_1().child(preset.label.clone()))
                .child(
                    div()
                        .text_size(theme::text_small())
                        .text_color(theme::text_faint())
                        .child(preset.time_label.clone()),
                )
                .on_click(
                    cx.listener(move |this, _, window, cx| this.schedule_preset(index, window, cx)),
                ),
            );
        }
        list = list
            .child(
                div()
                    .h(px(1.))
                    .mx(px(-4.))
                    .my(px(4.))
                    .bg(theme::popup_hover()),
            )
            .child(
                menu_row("schedule-custom".into(), tr("composer.schedule.custom"))
                    .aria_expanded(popover.custom.is_some())
                    .child(symbol("event", ICON_SIZE, theme::text_soft()))
                    .child(tr("composer.schedule.custom"))
                    .on_click(cx.listener(|this, _, window, cx| this.expand_custom(window, cx))),
            );
        let form = (popover.custom.as_ref()).map(|custom| self.render_custom_form(custom, cx));
        v_flex().child(list).children(form)
    }

    fn render_custom_form(&self, custom: &CustomForm, cx: &mut Context<Self>) -> Stateful<Div> {
        let choice = self.custom_choice(cx);
        let days = custom.dates.days();
        let chips = days.into_iter().enumerate().map(|(index, day)| {
            let selected = day.date == custom.dates.selected;
            let date = day.date;
            div()
                .id(ElementId::Name(format!("schedule-day-{index}").into()))
                .role(Role::RadioButton)
                .aria_label(day.label.clone())
                .aria_toggled(selected.into())
                .tab_stop_with_ring()
                .h(px(26.))
                .px(px(8.))
                .flex()
                .items_center()
                .rounded(px(6.))
                .text_size(theme::text_small())
                .cursor_pointer()
                .when(selected, |chip| {
                    chip.bg(theme::accent()).text_color(theme::on_accent())
                })
                .when(!selected, |chip| {
                    chip.bg(theme::popup_hover())
                        .text_color(theme::text_soft())
                        .hover(|chip| chip.bg(theme::border_strong()))
                })
                .child(day.label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(form) = this
                        .schedule
                        .as_mut()
                        .and_then(|popover| popover.custom.as_mut())
                    {
                        form.dates.selected = date;
                    }
                    cx.notify();
                }))
        });
        let valid = choice.is_ok();
        v_flex()
            .id("schedule-form")
            .group_named(tr("composer.schedule.custom"))
            .gap(px(8.))
            .p(px(10.))
            .child(
                h_flex()
                    .id("schedule-days")
                    .role(Role::RadioGroup)
                    .flex_wrap()
                    .gap(px(6.))
                    .children(chips),
            )
            .child(
                h_flex()
                    .gap(px(10.))
                    .items_center()
                    .child(
                        div()
                            .w(px(TIME_FIELD_WIDTH))
                            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                                match event.keystroke.key.as_str() {
                                    "enter" => this.confirm_custom(window, cx),
                                    "escape" => this.close_schedule(window, cx),
                                    _ => return,
                                }
                                cx.stop_propagation();
                            }))
                            .child(
                                TimeField::new(&custom.time_field)
                                    .accessibility_label(tr("calls.meeting.time")),
                            ),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .id("schedule-confirm")
                            .button_named(tr("composer.schedule.confirm"))
                            .aria_disabled(!valid)
                            .h(px(30.))
                            .px(px(14.))
                            .flex()
                            .items_center()
                            .rounded(px(6.))
                            .bg(theme::accent())
                            .text_color(theme::on_accent())
                            .text_size(theme::text_label())
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(tr("composer.schedule.confirm"))
                            .when(valid, |button| button.cursor_pointer())
                            .when(!valid, |button| button.opacity(DISABLED_OPACITY))
                            // Still a stop when its time passes, or the menu would lose the keyboard.
                            .tab_stop_with_ring()
                            .on_click(
                                cx.listener(|this, _, window, cx| this.confirm_custom(window, cx)),
                            ),
                    ),
            )
            .children(choice.err().map(|message| {
                read_news("schedule-problem", message)
                    .text_size(theme::text_small())
                    .text_color(theme::red_soft())
            }))
    }
}
