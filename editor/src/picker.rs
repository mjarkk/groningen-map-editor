//! The small window that asks which project to work on. Choosing one starts the MCP servers and opens its window.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use anyhow::Result;
use gpui::{prelude::FluentBuilder as _, *};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Root, Sizable as _, TitleBar,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputEvent, InputState},
    scroll::ScrollableElement as _,
    v_flex,
};
use gpui_kit_assets::IconName;

use crate::desktop;
use crate::library::Public;
use crate::mcp;
use crate::session::Session;
use crate::ui::{self, LOOK_FOR_CHANGES};

struct Picker {
    session: Arc<Session>,
    /// The domain name of external users.
    domain_input: Entity<InputState>,
    https: bool,
    _typed: Subscription,
    focus: FocusHandle,
    /// A project is being opened; this window goes when that is done.
    opening: bool,
    outdated: bool,
    _tick: Task<()>,
}

/// Opens the window; with `reopen` it goes on into that project by itself.
pub(crate) fn open(
    session: Arc<Session>,
    reopen: Option<String>,
    cx: &mut App,
) -> Task<Result<WindowHandle<Root>>> {
    let options = ui::window_options(size(px(440.), px(620.)), size(px(360.), px(500.)), cx);
    cx.open_window(options, move |window, cx| {
        ui::set_up(&session, window, cx);
        let view = cx.new(|cx| {
            let mut picker = Picker::new(session, window, cx);
            if let Some(name) = reopen {
                picker.choose(name, window, cx);
            }
            picker
        });
        cx.new(|cx| Root::new(view, window, cx))
    })
}

impl Picker {
    fn new(session: Arc<Session>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let public = session.library.public();
        let domain_input = cx.new(|cx| InputState::new(window, cx).placeholder("foo.bar.com"));
        domain_input.update(cx, |input, cx| input.set_value(public.domain, window, cx));
        let typed = cx.subscribe(&domain_input, |this: &mut Self, _, e: &InputEvent, cx| {
            if matches!(e, InputEvent::Change) {
                this.keep_public(cx);
            }
        });
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let tick = cx.spawn(async move |this, cx| {
            let mut status = String::new();
            loop {
                cx.background_executor().timer(LOOK_FOR_CHANGES).await;
                let ended = this.update(cx, |this, cx| {
                    if this.session.ended() {
                        ui::quit(&this.session, cx);
                        return true;
                    }
                    let outdated = desktop::replaced();
                    let now = this.session.status();
                    if outdated != this.outdated || now != status {
                        (this.outdated, status) = (outdated, now);
                        cx.notify();
                    }
                    false
                });
                if ended.unwrap_or(true) {
                    return;
                }
            }
        });
        Self {
            session,
            domain_input,
            https: public.https,
            _typed: typed,
            focus,
            opening: false,
            outdated: false,
            _tick: tick,
        }
    }

    fn busy(&self) -> bool {
        self.opening || self.session.busy.load(Ordering::Acquire)
    }

    /// As typed and ticked.
    fn public(&self, cx: &App) -> Result<Public> {
        Public::parse(&self.domain_input.read(cx).value(), self.https)
    }

    /// What is half typed is not kept.
    fn keep_public(&mut self, cx: &mut Context<Self>) {
        if let Ok(public) = self.public(cx)
            && let Err(e) = self.session.library.set_public(&public)
        {
            self.session.say(format!("Failed: {e:#}"));
        }
        cx.notify();
    }

    /// `job` opens a project; then the servers start and its window takes the place of this one.
    fn enter(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        job: impl FnOnce(&Session) -> Result<()> + Send + 'static,
    ) {
        if self.busy() {
            return;
        }
        self.opening = true;
        let session = self.session.clone();
        let here = window.window_handle();
        cx.spawn(async move |this, cx| {
            let server = session.clone();
            let served = cx.background_spawn(async move {
                job(&server)?;
                mcp::serve(server.clone(), mcp::window_port()).inspect_err(|_| {
                    // Not open without its servers.
                    server.leave(|| ()).ok();
                })
            });
            let opened = match served.await {
                Ok(servers) => {
                    let editor = cx.update(|cx| ui::open_editor(session.clone(), servers, cx));
                    editor.await.map(|_| ())
                }
                Err(e) => Err(e),
            };
            match opened {
                Ok(()) => {
                    here.update(cx, |_, window, _| window.remove_window()).ok();
                }
                Err(e) => {
                    session.say(format!("Failed: {e:#}"));
                    this.update(cx, |this, cx| {
                        this.opening = false;
                        cx.notify();
                    })
                    .ok();
                }
            }
        })
        .detach();
        cx.notify();
    }

    fn choose(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        self.session.say(format!("Opening {name}…"));
        self.enter(window, cx, move |s| s.open_named(&name));
    }

    fn pick_folder(
        &mut self,
        prompt: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
        job: impl FnOnce(&Session, PathBuf) -> Result<()> + Send + 'static,
    ) {
        let options = PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(prompt.into()),
        };
        let answer = cx.prompt_for_paths(options);
        cx.spawn_in(window, async move |this, cx| {
            let picked = answer.await;
            this.update_in(cx, |this, window, cx| match picked {
                Ok(Ok(Some(paths))) => {
                    if let Some(path) = paths.into_iter().next() {
                        this.enter(window, cx, move |s| job(s, path));
                    }
                }
                Ok(Err(e)) => this
                    .session
                    .say(format!("Cannot show the file window: {e:#}")),
                _ => {}
            })
            .ok();
        })
        .detach();
    }

    /// Asks first, then takes the project off the list.
    fn remove(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("Remove {name}?"),
            // The window of GPUI shows one short line.
            Some("Its files are kept in \"removed\"."),
            &["Cancel", "Remove"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await != Ok(1) {
                return;
            }
            this.update(cx, |this, cx| {
                if let Err(e) = this.session.remove_project(&name) {
                    this.session.say(format!("Failed: {e:#}"));
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The project that was open last.
    fn last(&self) -> Option<String> {
        let dir = self.session.last_project()?;
        self.session.library.name_of(&dir)
    }
}

impl Render for Picker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (background, foreground) = (theme.background, theme.foreground);
        let (muted, border, accent) = (theme.muted_foreground, theme.border, theme.accent);
        let danger = theme.danger;
        let port = mcp::window_port().saturating_add(1);
        let public = self.public(cx);
        // A whole address says itself whether it is HTTPS.
        let https = public.as_ref().map_or(self.https, |p| p.https);
        let (note, color) = match public.map(|p| p.url()) {
            Err(e) => (format!("{e:#}"), danger),
            Ok(None) => (
                "Without one, external users can only connect from this computer.".to_owned(),
                muted,
            ),
            Ok(Some(url)) if !https => (
                format!(
                    "{url} has to lead to 127.0.0.1:{port}. Without HTTPS tokens can be read on the way."
                ),
                danger,
            ),
            Ok(Some(url)) => (format!("{url} has to lead to 127.0.0.1:{port}."), muted),
        };
        let (busy, last) = (self.busy(), self.last());
        let projects = self.session.library.list();
        let none = projects.is_empty();
        let rows = projects.into_iter().enumerate().map(|(i, name)| {
            let (chosen, gone) = (name.clone(), name.clone());
            let was_last = last.as_ref() == Some(&name);
            h_flex()
                .id(("project", i))
                .flex_none()
                .px_3()
                .py_2()
                .gap_2()
                .rounded_md()
                .border_1()
                .border_color(border)
                .cursor_pointer()
                .hover(|d| d.bg(accent))
                .child(div().flex_1().min_w_0().truncate().text_sm().child(name))
                .when(was_last, |d| {
                    d.child(div().text_xs().text_color(muted).child("last opened"))
                })
                .child(
                    Button::new(("forget", i))
                        .ghost()
                        .xsmall()
                        .disabled(busy)
                        .icon(IconName::X)
                        .tooltip("Remove this project")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.remove(gone.clone(), window, cx);
                        })),
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.choose(chosen.clone(), window, cx);
                }))
        });
        let rows: Vec<_> = rows.collect();
        v_flex()
            .size_full()
            .bg(background)
            .text_color(foreground)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, e: &KeyDownEvent, window, cx| {
                // Not while typing in a field.
                if e.keystroke.key == "enter"
                    && this.focus.is_focused(window)
                    && let Some(name) = this.last()
                {
                    this.choose(name, window, cx);
                }
            }))
            .child(TitleBar::new().child(div().text_sm().child("Groningen Map Editor")))
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .p_4()
                    .gap_3()
                    .child(div().text_lg().child("Choose a project"))
                    .child(
                        div().relative().flex_1().min_h_0().child(
                            v_flex()
                                .size_full()
                                .gap_2()
                                .when(none, |d| {
                                    d.child(div().text_sm().text_color(muted).child(
                                        "No projects yet. Import a BeamNG level, or add a project folder.",
                                    ))
                                })
                                .children(rows)
                                .overflow_y_scrollbar(),
                        ),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("import")
                                    .small()
                                    .outline()
                                    .disabled(busy)
                                    .icon(IconName::Import)
                                    .label("Import")
                                    .tooltip("Make a new project from a BeamNG level folder")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.pick_folder("Choose level", window, cx, |s, level| {
                                            s.import(&level)
                                        })
                                    })),
                            )
                            .child(
                                Button::new("add")
                                    .small()
                                    .outline()
                                    .disabled(busy)
                                    .icon(IconName::FolderPlus)
                                    .label("Add folder")
                                    .tooltip(
                                        "Copy a project folder into the list; the folder stays as it is",
                                    )
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.pick_folder("Choose project", window, cx, |s, dir| {
                                            s.add_folder(&dir)
                                        })
                                    })),
                            )
                            .child(div().flex_1())
                            .when(self.outdated, |d| {
                                d.child(
                                    Button::new("restart")
                                        .small()
                                        .primary()
                                        .label("Restart to update")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            if let Err(e) = this.session.restart() {
                                                this.session.say(format!("Failed: {e:#}"));
                                            }
                                            cx.notify();
                                        })),
                                )
                            }),
                    )
                    .child(
                        v_flex()
                            .gap_2()
                            .pt_3()
                            .border_t_1()
                            .border_color(border)
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .child("DOMAIN NAME FOR EXTERNAL USERS"),
                            )
                            .child(Input::new(&self.domain_input).small())
                            .child(
                                Checkbox::new("https")
                                    .label("Protected over HTTPS")
                                    .checked(https)
                                    .on_click(cx.listener(|this, checked: &bool, window, cx| {
                                        // A typed `https://` would have the last word.
                                        if let Ok(public) = this.public(cx) {
                                            this.domain_input.update(cx, |input, cx| {
                                                input.set_value(public.domain, window, cx)
                                            });
                                        }
                                        this.https = *checked;
                                        this.keep_public(cx);
                                    })),
                            )
                            .child(div().text_xs().text_color(color).child(note)),
                    )
                    .child(
                        div()
                            .min_h(px(32.))
                            .text_xs()
                            .text_color(muted)
                            .child(self.session.status()),
                    ),
            )
    }
}
