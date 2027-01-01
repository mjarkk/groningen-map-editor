//! Feedback in the window: the pins that are close by, reading one, and leaving one on a spot.

use glam::Vec3;
use gpui::{prelude::FluentBuilder as _, *};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{InputEvent, Textarea, TextareaState},
    v_flex,
};
use gpui_kit_assets::IconName;

use super::{Editor, Key, rgb_of};
use crate::feedback::{self, COLOR};
use crate::mcp::first_hit;
use crate::model::now;
use crate::render::View;
use crate::session::Session;

/// Pins with words beside them at once.
const MOST: usize = 30;
/// A press that moved less than so many pixels was a click and no drag.
const STILL: f32 = 4.0;

#[derive(Clone, Copy, Default)]
enum Doing {
    #[default]
    Nothing,
    /// The next click on the map says where.
    Placing,
    Writing(Vec3),
    Reading(u64),
}

pub(super) struct Note {
    doing: Doing,
    text: Entity<TextareaState>,
    _typed: Subscription,
    /// Where the left button went down, while it can still become a click.
    pressed: Option<Point<Pixels>>,
    /// The server is being asked.
    sending: bool,
}

impl Note {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Editor>) -> Self {
        let text = cx.new(|cx| {
            let state = TextareaState::new(window, cx).auto_grow(3, 8).submit_on_enter(true);
            state.placeholder("What is wrong or missing here?")
        });
        let typed = cx.subscribe_in(&text, window, |this, _, e: &InputEvent, window, cx| {
            if matches!(e, InputEvent::PressEnter { shift: false, .. }) {
                this.send_feedback(window, cx);
            }
        });
        Self { doing: Doing::Nothing, text, _typed: typed, pressed: None, sending: false }
    }

    /// The spot that new feedback is being written for.
    pub(super) fn spot(&self) -> Option<Vec3> {
        match self.doing {
            Doing::Writing(at) => Some(at),
            _ => None,
        }
    }
}

fn ago(at: u64) -> String {
    match now().saturating_sub(at) {
        0..60 => "just now".into(),
        s @ 60..7200 => format!("{} min ago", s / 60),
        s @ 7200..172_800 => format!("{} h ago", s / 3600),
        s => format!("{} days ago", s / 86_400),
    }
}

impl Editor {
    pub(super) fn draw_pins(&self, key: &Key, view: &mut View) {
        let before = view.lines.len();
        if self.pinned {
            let all = self.session.online.feedback();
            let size = (key.width as f32, key.height as f32);
            for shown in feedback::in_view(&all, &key.camera, size).iter().take(MOST) {
                feedback::pin(shown.what.at.into(), &mut view.lines);
            }
        }
        if let Some(at) = key.spot {
            feedback::pin(at, &mut view.lines);
        }
        // From above, roofs would hide them.
        view.on_top |= view.lines.len() > before && key.camera.flat.is_some();
    }

    pub(super) fn press(&mut self, at: Point<Pixels>) {
        self.note.pressed = Some(at);
        if matches!(self.note.doing, Doing::Reading(_)) {
            self.note.doing = Doing::Nothing;
        }
    }

    pub(super) fn let_go(&mut self, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(from) = self.note.pressed.take() else { return };
        let moved = f32::from(at.x - from.x).hypot(f32::from(at.y - from.y));
        if moved < STILL && matches!(self.note.doing, Doing::Placing) {
            self.write_at(at, window, cx);
        }
    }

    /// Starts writing about what is at this place of the window.
    pub(super) fn write_at(&mut self, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let bounds = self.area.0;
        let (x, y) = (f32::from(at.x - bounds.origin.x), f32::from(at.y - bounds.origin.y));
        let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
        if self.session.online.overview().me.is_empty() || w < 1.0 || h < 1.0 {
            return;
        }
        let (from, dir) = self.camera.ray(x, y, w, h);
        let Ok(world) = self.session.world() else { return };
        // An edit in progress holds the world for a moment.
        let Some(hit) = world.try_read().map(|w| first_hit(&w, from, dir)) else { return };
        let Some(hit) = hit else {
            self.session.say("There is nothing there to leave feedback on");
            return cx.notify();
        };
        // What was typed stays when only the spot is chosen anew.
        if !matches!(self.note.doing, Doing::Writing(_)) {
            self.note.text.update(cx, |t, cx| t.set_value("", window, cx));
        }
        self.note.doing = Doing::Writing(hit.pos);
        self.note.text.update(cx, |t, cx| t.focus(window, cx));
        cx.notify();
    }

    pub(super) fn close_feedback(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.note.doing = Doing::Nothing;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Asks the server beside the window. `then` runs when it said yes; a no shows as a message.
    fn ask_server(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        job: impl FnOnce(&Session) -> anyhow::Result<()> + Send + 'static,
        then: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if self.note.sending {
            return;
        }
        self.note.sending = true;
        let session = self.session.clone();
        cx.spawn_in(window, async move |this, cx| {
            let done = cx.background_spawn(async move {
                let done = job(&session);
                if let Err(e) = &done {
                    session.say(format!("Failed: {e:#}"));
                }
                done.is_ok()
            });
            let done = done.await;
            this.update_in(cx, |this, window, cx| {
                this.note.sending = false;
                if done {
                    then(this, window, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn send_feedback(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(at) = self.note.spot() else { return };
        let text = self.note.text.read(cx).value().trim().to_owned();
        if text.is_empty() {
            return;
        }
        let job = move |s: &Session| s.add_feedback(at, &text).map(|f| s.say(format!("Left feedback #{}", f.id)));
        self.ask_server(window, cx, job, Self::close_feedback);
    }

    pub(super) fn feedback_button(&self, cx: &mut Context<Self>) -> Button {
        Button::new("leave-feedback")
            .ghost()
            .small()
            .icon(IconName::MessageSquarePlus)
            .label("Feedback")
            .tooltip("Leave feedback on a spot: click here and then there, or right-click the spot")
            .selected(matches!(self.note.doing, Doing::Placing))
            .disabled(self.session.online.overview().me.is_empty())
            .on_click(cx.listener(|this, _, window, cx| {
                this.note.doing = match this.note.doing {
                    Doing::Placing => Doing::Nothing,
                    _ => Doing::Placing,
                };
                window.focus(&this.focus, cx);
                cx.notify();
            }))
    }

    /// Who said what beside each pin that is close by.
    pub(super) fn feedback_chips(&self, cx: &mut Context<Self>) -> Vec<impl IntoElement + use<>> {
        if !self.pinned || self.session.dir().is_none() {
            return vec![];
        }
        let size = self.area.0.size;
        let size = (f32::from(size.width), f32::from(size.height));
        let all = self.session.online.feedback();
        let shown = feedback::in_view(&all, &self.camera, size);
        shown
            .iter()
            .take(MOST)
            // The nearest on top.
            .rev()
            .map(|s| {
                let id = s.what.id;
                let first = s.what.text.lines().next().unwrap_or_default();
                div()
                    .id(("feedback", id as usize))
                    .absolute()
                    .left(px(s.x + 8.0))
                    .top(px((s.y - 20.0).max(0.0)))
                    .max_w(px(240.))
                    .px_2()
                    .py(px(2.))
                    .rounded_md()
                    .bg(rgba(0x000000c0))
                    .border_1()
                    .border_color(rgb_of(COLOR))
                    .text_xs()
                    .text_color(white())
                    .cursor_pointer()
                    .child(div().truncate().child(format!("{}: {first}", s.what.by)))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.note.doing = Doing::Reading(id);
                        cx.notify();
                    }))
            })
            .collect()
    }

    /// At the top of the map: where to click, the text of new feedback, or one that is read.
    pub(super) fn feedback_card(&mut self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let theme = cx.theme();
        let (background, border, muted) = (theme.background, theme.border, theme.muted_foreground);
        let small = move |text: String| div().text_xs().text_color(muted).child(text);
        let close = |id: &'static str, label: &'static str, cx: &mut Context<Self>| {
            let close = cx.listener(|this, _, window, cx| this.close_feedback(window, cx));
            Button::new(id).ghost().small().label(label).on_click(close)
        };
        let card = v_flex().gap_2();
        let card = match self.note.doing {
            Doing::Nothing => return None,
            Doing::Placing => card.child(small("Click the spot that the feedback is about · Esc cancels".into())),
            Doing::Writing(at) => card
                .w(px(360.))
                .child(div().text_sm().child("Feedback on this spot"))
                .child(Textarea::new(&self.note.text))
                .child(small("Everybody sees it. Enter sends, Shift+Enter for a new line.".into()))
                .child(
                    h_flex()
                        .justify_between()
                        .child(small(format!("at ({:.0}, {:.0}, {:.0})", at.x, at.y, at.z)))
                        .child(
                            h_flex().gap_2().child(close("cancel-feedback", "Cancel", cx)).child(
                                Button::new("send-feedback")
                                    .primary()
                                    .small()
                                    .label("Leave feedback")
                                    .disabled(self.note.sending)
                                    .on_click(cx.listener(|this, _, window, cx| this.send_feedback(window, cx))),
                            ),
                        ),
                ),
            Doing::Reading(id) => {
                let all = self.session.online.feedback();
                // Somebody may have resolved or deleted it meanwhile.
                let f = all.iter().find(|f| f.id == id && f.resolved.is_none())?;
                let mine = f.by == self.session.online.overview().me;
                let act = |id: &'static str, label: &'static str, job: fn(&Session, u64) -> anyhow::Result<()>, cx: &mut Context<Self>| {
                    let number = f.id;
                    let click = cx.listener(move |this, _, window, cx| {
                        this.ask_server(window, cx, move |s| job(s, number), Self::close_feedback);
                    });
                    Button::new(id).small().label(label).disabled(self.note.sending).on_click(click)
                };
                let resolve = act("resolve-feedback", "Resolve", |s, id| s.resolve_feedback(id, true, None), cx).primary();
                let delete = mine.then(|| act("delete-feedback", "Delete", Session::delete_feedback, cx).danger());
                card.w(px(360.))
                    .child(small(format!("#{id} · {} · {} · tile {}", f.by, ago(f.made), feedback::tile_of(f).short())))
                    .child(div().text_sm().children(f.text.lines().map(|l| div().min_h(px(8.)).child(l.to_owned()))))
                    .child(h_flex().justify_end().gap_2().children(delete).child(close("close-feedback", "Close", cx)).child(resolve))
            }
        };
        Some(
            div().absolute().left_0().right_0().top_3().flex().justify_center().child(
                card.occlude()
                    // Clicks and the wheel here are not for the map below.
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                    .on_scroll(|_, _, cx| cx.stop_propagation())
                    .p_3()
                    .rounded_lg()
                    .border_1()
                    .border_color(border)
                    .bg(background)
                    .shadow_lg()
                    .when(matches!(self.note.doing, Doing::Reading(_)), |d| d.border_color(rgb_of(COLOR))),
            ),
        )
    }
}
