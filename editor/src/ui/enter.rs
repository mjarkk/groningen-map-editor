//! The first window: asks for the token when there is none yet, opens the map, and makes place for the window of the map.

use std::sync::Arc;

use gpui::{prelude::FluentBuilder as _, *};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Root, TitleBar,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};

use super::{LOOK_FOR_CHANGES, open_editor, quit, set_up, update_button, window_options};
use crate::library;
use crate::mcp;
use crate::remote::Access;
use crate::session::Session;
use crate::update::{self, State};

struct Enter {
    session: Arc<Session>,
    token: Entity<InputState>,
    _typed: Subscription,
    /// The map is being opened; this window goes when that is done.
    opening: bool,
    problem: Option<SharedString>,
    status: String,
    /// One that is too old for the server cannot get further than this window.
    update: State,
    _tick: Task<()>,
}

/// Opens the window. When this person was here before, it goes on to the map by itself, unless `ask`.
pub(super) fn open(session: Arc<Session>, ask: bool, cx: &mut App) -> Task<Result<WindowHandle<Root>>> {
    let options = window_options(size(px(480.), px(380.)), size(px(400.), px(340.)), cx);
    cx.open_window(options, move |window, cx| {
        set_up(&session, window, cx);
        let known = matches!(Access::read(&session.library.access()), Ok(Some(_)));
        let view = cx.new(|cx| {
            let mut enter = Enter::new(session, window, cx);
            if known && !ask {
                enter.go(None, window, cx);
            }
            enter
        });
        cx.new(|cx| Root::new(view, window, cx))
    })
}

impl Enter {
    fn new(session: Arc<Session>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let token = cx.new(|cx| InputState::new(window, cx).placeholder("gme_…"));
        token.update(cx, |input, cx| input.focus(window, cx));
        let typed = cx.subscribe_in(&token, window, |this, _, e: &InputEvent, window, cx| {
            if matches!(e, InputEvent::PressEnter { .. }) {
                this.sign_in(window, cx);
            }
        });
        let tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(LOOK_FOR_CHANGES).await;
                let ended = this.update(cx, |this, cx| {
                    if this.session.ended() {
                        quit(&this.session, cx);
                        return true;
                    }
                    let status = this.session.status();
                    let update = update::state();
                    if status != this.status || update != this.update {
                        (this.status, this.update) = (status, update);
                        cx.notify();
                    }
                    false
                });
                if ended.unwrap_or(true) {
                    return;
                }
            }
        });
        let status = session.status();
        Self { session, token, _typed: typed, opening: false, problem: None, status, update: State::default(), _tick: tick }
    }

    fn restart(&mut self, cx: &mut Context<Self>) {
        let session = self.session.clone();
        cx.spawn(async move |this, cx| {
            if let Err(e) = cx.background_spawn(async move { session.restart() }).await {
                this.update(cx, |this, cx| {
                    this.problem = Some(format!("{e:#}").into());
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    fn sign_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match Access::new(&library::server(), &self.token.read(cx).value()) {
            Ok(access) => self.go(Some(access), window, cx),
            Err(e) => {
                self.problem = Some(format!("{e:#}").into());
                cx.notify();
            }
        }
    }

    /// Opens the map; then the server for agents starts and the window of the map takes the place of this one.
    fn go(&mut self, access: Option<Access>, window: &mut Window, cx: &mut Context<Self>) {
        if self.opening {
            return;
        }
        (self.opening, self.problem) = (true, None);
        let session = self.session.clone();
        let here = window.window_handle();
        cx.spawn(async move |this, cx| {
            let server = session.clone();
            let served = cx.background_spawn(async move {
                server.enter(access)?;
                mcp::serve(server.clone(), mcp::window_port()).inspect_err(|_| {
                    // Not open without its server.
                    server.leave(|| ()).ok();
                })
            });
            let opened = match served.await {
                Ok(served) => {
                    let editor = cx.update(|cx| open_editor(session.clone(), served, cx));
                    editor.await.map(|_| ())
                }
                Err(e) => Err(e),
            };
            match opened {
                Ok(()) => {
                    here.update(cx, |_, window, _| window.remove_window()).ok();
                }
                Err(e) => {
                    this.update(cx, |this, cx| {
                        (this.opening, this.problem) = (false, Some(format!("{e:#}").into()));
                        cx.notify();
                    })
                    .ok();
                }
            }
        })
        .detach();
        cx.notify();
    }
}

impl Render for Enter {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (muted, danger) = (theme.muted_foreground, theme.danger);
        let server = library::server();
        let server = server.trim_start_matches("https://").to_owned();
        let form = v_flex()
            .gap_3()
            .child(
                div()
                    .text_sm()
                    .text_color(muted)
                    .child(format!("Give your token for {server}. Whoever manages the map has it for you.")),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().child(Input::new(&self.token).disabled(self.opening)))
                    .child(
                        Button::new("enter")
                            .primary()
                            .label("Open the map")
                            .disabled(self.opening)
                            .on_click(cx.listener(|this, _, window, cx| this.sign_in(window, cx))),
                    ),
            );
        v_flex()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(TitleBar::new().child(div().text_sm().child("Groningen Map Editor")))
            .child(
                v_flex()
                    .flex_1()
                    .p_6()
                    .gap_4()
                    .justify_center()
                    .child(div().text_lg().child("The map of Groningen"))
                    .child(form)
                    .when(self.opening, |d| {
                        d.child(div().text_sm().text_color(muted).child(self.status.clone()))
                    })
                    .children(self.problem.clone().map(|p| div().text_sm().text_color(danger).child(p)))
                    .when(matches!(self.update, State::Ready(_)), |d| {
                        let restart = cx.listener(|this, _, _, cx| this.restart(cx));
                        d.child(h_flex().child(update_button(&self.update).disabled(self.opening).on_click(restart)))
                    }),
            )
    }
}
