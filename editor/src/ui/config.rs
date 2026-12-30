//! The Config page of the open project: how agents connect, its external users, its backups, and saving and export.

use std::collections::BTreeMap;

use gpui::{prelude::FluentBuilder as _, *};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::Input,
    menu::{DropdownMenu as _, PopupMenuItem},
    scroll::ScrollableElement as _,
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit_assets::IconName;

use super::{Editor, Watching, segmented};
use crate::backup;
use crate::model::now;
use crate::users;

const AUTOSAVE_CHOICES: [u32; 6] = [0, 1, 2, 5, 10, 30];

#[derive(Clone, Copy, Default, PartialEq)]
pub(super) enum Section {
    #[default]
    Connect,
    Users,
    Backups,
    Project,
}

/// The colours the parts of the page share.
#[derive(Clone, Copy)]
struct Look {
    muted: Hsla,
    border: Hsla,
    card: Hsla,
    back: Hsla,
}

impl Look {
    fn of(cx: &App) -> Self {
        let theme = cx.theme();
        Self {
            muted: theme.muted_foreground,
            border: theme.border,
            card: theme.group_box,
            back: theme.background,
        }
    }

    fn card(&self) -> Div {
        v_flex()
            .rounded_lg()
            .border_1()
            .border_color(self.border)
            .bg(self.card)
    }

    /// One line of a card; all but the first have a line above.
    fn row(&self, first: bool) -> Div {
        let border = self.border;
        h_flex()
            .min_h(px(52.))
            .px_4()
            .py_2()
            .gap_3()
            .when(!first, |d| d.border_t_1().border_color(border))
    }

    fn note(&self, text: impl Into<SharedString>) -> Div {
        div().text_xs().text_color(self.muted).child(text.into())
    }

    fn heading(&self, title: &'static str, about: &'static str) -> Div {
        v_flex()
            .gap_1()
            .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
            .child(div().text_sm().text_color(self.muted).child(about))
    }
}

/// `4.2 MB`.
fn amount(bytes: u64) -> String {
    let (mut n, mut unit) = (bytes as f64, "B");
    for next in ["KB", "MB", "GB", "TB"] {
        if n < 1024.0 {
            break;
        }
        (n, unit) = (n / 1024.0, next);
    }
    match unit {
        "B" | "KB" => format!("{n:.0} {unit}"),
        _ => format!("{n:.1} {unit}"),
    }
}

/// `2026-12-09` -> `9 Dec`.
fn short_day(day: &str) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let number = |at| day.get::<std::ops::Range<usize>>(at)?.parse::<usize>().ok();
    let month = number(5..7).and_then(|m| MONTHS.get(m.checked_sub(1)?));
    match (number(8..10), month) {
        (Some(d), Some(month)) => format!("{d} {month}"),
        _ => day.to_owned(),
    }
}

/// How long ago, shortly: `12 min`.
fn since(minutes: u64) -> String {
    match minutes {
        0..60 => format!("{minutes} min"),
        60..1440 => format!("{} h", minutes / 60),
        _ => format!("{} days", minutes / 1440),
    }
}

/// What a user sent and received on the last three days with any of it, the latest at the right.
fn traffic_graph(
    user: usize,
    days: Option<&BTreeMap<String, users::Bytes>>,
    (up, down): (Hsla, Hsla),
    muted: Hsla,
) -> Div {
    const HIGH: f32 = 32.0;
    let graph = h_flex()
        .flex_none()
        .justify_end()
        .gap_3()
        .w(px(264.))
        .text_xs();
    let mut last: Vec<_> = days.into_iter().flatten().rev().take(3).collect();
    last.reverse();
    if last.is_empty() {
        return graph.child(div().text_color(muted).child("No traffic yet"));
    }
    let both = last.iter().flat_map(|(_, b)| [b.sent, b.received]);
    let most = both.max().unwrap_or_default().max(1) as f32;
    let sent = last.iter().map(|(_, b)| b.sent).sum();
    let received = last.iter().map(|(_, b)| b.received).sum();
    let bar = |bytes: u64, color: Hsla| {
        // What is there at all can be seen.
        let high = match bytes {
            0 => 0.0,
            n => (n as f32 / most * HIGH).max(2.0),
        };
        div().w(px(8.)).h(px(high)).rounded_t_sm().bg(color)
    };
    let columns = last.into_iter().enumerate().map(|(i, (day, bytes))| {
        let day = short_day(day);
        let tip = format!(
            "{day}: {} sent, {} received",
            amount(bytes.sent),
            amount(bytes.received)
        );
        v_flex()
            .id(("traffic", user * 3 + i))
            .w(px(44.))
            .items_center()
            .child(
                h_flex()
                    .h(px(HIGH))
                    .items_end()
                    .gap(px(3.))
                    .child(bar(bytes.sent, up))
                    .child(bar(bytes.received, down)),
            )
            .child(div().text_color(muted).child(day))
            .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
    });
    graph
        .child(
            v_flex()
                .items_end()
                .child(div().text_color(up).child(format!("{} sent", amount(sent))))
                .child(
                    div()
                        .text_color(down)
                        .child(format!("{} received", amount(received))),
                ),
        )
        .child(h_flex().gap_1().items_start().children(columns))
}

/// A button that puts `text` on the clipboard.
fn copy_button(id: impl Into<ElementId>, label: &'static str, text: String) -> Button {
    Button::new(id)
        .small()
        .outline()
        .icon(IconName::Copy)
        .label(label)
        .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(text.clone())))
}

/// A line that shows more when clicked.
fn more(
    at: usize,
    title: &'static str,
    text: &'static str,
    open: bool,
    look: Look,
    cx: &mut Context<Editor>,
) -> Div {
    v_flex()
        .items_start()
        .gap_1()
        .child(
            Button::new(("more-about", at))
                .ghost()
                .xsmall()
                .icon(if open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .label(title)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.unfolded[at] = !this.unfolded[at];
                    cx.notify();
                })),
        )
        .when(open, |d| {
            d.child(div().max_w(px(600.)).child(look.note(text)))
        })
}

impl Editor {
    pub(super) fn config_view(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let look = Look::of(cx);
        let section = self.section;
        let users = self.session.users().map_or(0, |u| u.len());
        let backed_up = self
            .session
            .backups()
            .first()
            .map(|path| since(backup::age(path).as_secs() / 60));
        let entries = [
            (Section::Connect, "Connect agent", None),
            (
                Section::Users,
                "External users",
                (users > 0).then(|| users.to_string()),
            ),
            (Section::Backups, "Backups", backed_up),
            (Section::Project, "Project", None),
        ];
        let entries = entries
            .into_iter()
            .enumerate()
            .map(|(i, (to, label, hint))| {
                Button::new(("section", i))
                    .ghost()
                    .selected(section == to)
                    .w_full()
                    .child(
                        h_flex()
                            .w(px(176.))
                            .justify_between()
                            .text_sm()
                            .child(label)
                            .children(hint.map(|h| look.note(h))),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.section = to;
                        cx.notify();
                    }))
            });
        let entries: Vec<_> = entries.collect();
        let shown = match section {
            Section::Connect => self.connect_section(look, cx),
            Section::Users => self.users_section(look, cx),
            Section::Backups => self.backups_section(look, cx),
            Section::Project => self.project_section(look, cx),
        };
        let head = h_flex()
            .justify_between()
            .child(
                div()
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Config"),
            )
            .child(
                Button::new("config-done")
                    .small()
                    .outline()
                    .label("Done")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.watching = Watching::Map;
                        cx.notify();
                    })),
            );
        div().id("config").flex_1().min_w_0().h_full().child(
            v_flex()
                .items_center()
                .child(
                    v_flex()
                        .w_full()
                        .max_w(px(1080.))
                        .p_6()
                        .gap_6()
                        .child(head)
                        .child(
                            h_flex()
                                .items_start()
                                .gap_8()
                                .child(
                                    v_flex()
                                        .flex_none()
                                        .w(px(200.))
                                        .gap(px(2.))
                                        .children(entries),
                                )
                                .child(shown.flex_1().min_w_0()),
                        ),
                )
                .overflow_y_scrollbar(),
        )
    }

    /// How an agent on this computer is connected.
    fn connect_section(&mut self, look: Look, cx: &mut Context<Self>) -> Div {
        let address = self.server.admin.clone();
        let command = self.command();
        let theme = cx.theme();
        let (success, mono) = (theme.success, theme.mono_font_family.clone());
        let card = look
            .card()
            .p_4()
            .gap_3()
            .child(
                h_flex()
                    .gap_2()
                    .text_sm()
                    .child(div().size_2().rounded_full().bg(success))
                    .child("MCP server is running")
                    .child(look.note(address)),
            )
            .child(
                div()
                    .p_3()
                    .rounded_md()
                    .border_1()
                    .border_color(look.border)
                    .bg(look.back)
                    .font_family(mono)
                    .text_xs()
                    .child(command.clone()),
            )
            .child(h_flex().child(self.copy_command(command, cx)));
        v_flex()
            .gap_4()
            .child(look.heading(
                "Connect agent",
                "Run this once, and Claude Code can work on the map.",
            ))
            .child(card)
            .child(look.note(
                "Reachable from this computer only. Agents elsewhere connect as an external user.",
            ))
    }

    /// Connects Claude Code on this computer.
    pub(super) fn command(&self) -> String {
        let address = &self.server.admin;
        format!("claude mcp add --transport http beamng-maps {address}")
    }

    /// Copies the command that connects Claude Code, and says that it did.
    pub(super) fn copy_command(&self, command: String, cx: &mut Context<Self>) -> Button {
        Button::new("copy-command")
            .primary()
            .icon(if self.copied {
                IconName::Check
            } else {
                IconName::Copy
            })
            .label(if self.copied {
                "Copied"
            } else {
                "Copy command"
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(command.clone()));
                this.copied = true;
                cx.notify();
            }))
    }

    /// The external users of the open project.
    fn users_section(&mut self, look: Look, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        let (up, down, face) = (theme.blue, theme.green, theme.secondary);
        let traffic = self.session.traffic();
        let public = self.session.library.public();
        // Where their agents connect to.
        let remote = public.url().or_else(|| self.server.remote.clone().ok());
        let users = self.session.users();
        let problem = users.as_ref().err().map(|e| look.note(format!("{e:#}")));
        let users = users.unwrap_or_default();
        let nobody = users.is_empty();
        let add = look
            .row(true)
            .child(div().flex_1().child(Input::new(&self.name_input)))
            .child(
                Button::new("add-user")
                    .primary()
                    .icon(IconName::UserPlus)
                    .label("Add user")
                    .on_click(cx.listener(|this, _, window, cx| this.add_user(window, cx))),
            );
        let me = cx.entity();
        let rows = users.into_iter().enumerate().map(|(i, user)| {
            let days = now().saturating_sub(user.since) / 86_400;
            let made = match (&user.token, days) {
                (None, _) => "Token from before tokens were kept, so it cannot be copied".to_owned(),
                (_, 0) => "Token made today".to_owned(),
                (_, 1) => "Token made yesterday".to_owned(),
                (_, n) => format!("Token made {n} days ago"),
            };
            let initial: String = user.name.chars().take(1).flat_map(char::to_uppercase).collect();
            let graph = traffic_graph(i, traffic.get(&user.name), (up, down), look.muted);
            let token = user.token.clone();
            let main = match &token {
                Some(token) => match &remote {
                    Some(at) => copy_button(
                        ("copy-for", i),
                        "Copy command",
                        format!(
                            "claude mcp add --transport http beamng-maps {at} --header \"Authorization: Bearer {token}\""
                        ),
                    )
                    .tooltip("The command that connects their Claude Code"),
                    None => copy_button(("copy-token", i), "Copy token", token.clone()),
                },
                None => {
                    let name = user.name.clone();
                    Button::new(("renew", i))
                        .small()
                        .outline()
                        .label("New token")
                        .tooltip("The old token stops working")
                        .on_click(cx.listener(move |this, _, _, cx| this.renew_user(&name, cx)))
                }
            };
            let (me, name) = (me.clone(), user.name.clone());
            let menu = Button::new(("user-menu", i))
                .small()
                .ghost()
                .icon(IconName::Ellipsis)
                .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                    if let Some(token) = token.clone() {
                        menu = menu.item(PopupMenuItem::new("Copy token").on_click(
                            move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(token.clone()))
                            },
                        ));
                    }
                    let (renewed, again) = (me.clone(), name.clone());
                    let (removed, gone) = (me.clone(), name.clone());
                    menu.item(
                        PopupMenuItem::new("New token, the old one stops working").on_click(
                            move |_, _, cx| {
                                renewed.update(cx, |this, cx| this.renew_user(&again, cx))
                            },
                        ),
                    )
                    .separator()
                    .item(
                        PopupMenuItem::new("Remove user")
                            .danger()
                            .on_click(move |_, _, cx| {
                                removed.update(cx, |this, cx| this.remove_user(&gone, cx))
                            }),
                    )
                });
            look.row(false)
                .child(
                    div()
                        .flex_none()
                        .size_8()
                        .rounded_full()
                        .bg(face)
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_sm()
                        .child(initial),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(div().truncate().text_sm().child(user.name))
                        .child(look.note(made)),
                )
                .child(graph)
                .child(
                    h_flex()
                        .flex_none()
                        .w(px(176.))
                        .justify_end()
                        .gap_1()
                        .child(main)
                        .child(menu),
                )
        });
        let rows: Vec<_> = rows.collect();
        let list = look
            .card()
            .child(add)
            .when(nobody, |d| {
                d.child(look.row(false).child(look.note("There are none yet.")))
            })
            .children(rows);
        v_flex()
            .gap_4()
            .child(
                v_flex()
                    .gap_1()
                    .child(look.heading(
                        "External users",
                        "Their agents can work on this project, and on no other, while it is open here.",
                    ))
                    .child(more(
                        0,
                        "What they can and cannot do",
                        "They cannot read or write files on this computer, export or switch projects. What they build is \
                         part of your map: look at it before you play it.",
                        self.unfolded[0],
                        look,
                        cx,
                    )),
            )
            .children(problem)
            .child(list)
            .child(self.how_they_connect(look))
    }

    /// Where external users connect to: with their agents, and with a browser to look around.
    fn how_they_connect(&mut self, look: Look) -> Div {
        let public = self.session.library.public();
        let line = |first: bool, what: &'static str| {
            look.row(first)
                .child(div().flex_none().w(px(170.)).text_sm().child(what))
        };
        let shown = |text: String| div().flex_1().min_w_0().child(look.note(text));
        let (mcp, note) = match (&self.server.remote, public.url()) {
            (Err(why), _) => (None, format!("Their MCP server did not start: {why}.")),
            (Ok(local), Some(url)) => {
                let plain = match public.https {
                    true => "",
                    false => " Without HTTPS a token can be read on the way.",
                };
                let local = local
                    .trim_start_matches("http://")
                    .trim_end_matches("/remote/mcp");
                let note = format!("The address has to lead to {local} on this computer.{plain}");
                (Some(url), note)
            }
            (Ok(local), None) => (
                Some(local.clone()),
                "Reachable from this computer only. With a tunnel in front of its port, give the tunnel's domain name \
                 in the project picker."
                    .to_owned(),
            ),
        };
        let mut card = look.card();
        if let Some(mcp) = mcp {
            card = card.child(
                line(true, "MCP server")
                    .child(shown(mcp.clone()))
                    .child(copy_button("copy-mcp", "Copy", mcp)),
            );
        }
        let local = self.server.remote.clone().ok();
        if let Some(local) = local {
            let url = public
                .web_url()
                .unwrap_or_else(|| local.trim_end_matches("remote/mcp").to_owned());
            card = card.child(
                line(false, "Web view")
                    .child(shown(url.clone()))
                    .child(copy_button("copy-web", "Copy", url)),
            );
        }
        v_flex()
            .gap_2()
            .child(look.note("How they connect"))
            .child(card)
            .child(look.note(note))
            .child(look.note(
                "In a browser they look around with their token. The map is drawn here and only pictures of it are sent: \
                 nothing while nobody moves or changes anything.",
            ))
    }

    /// The backups of the open project, and the other computer they go to.
    fn backups_section(&mut self, look: Look, cx: &mut Context<Self>) -> Div {
        let busy = self.busy();
        let sent = self.session.sent();
        let backups = self.session.backups();
        let none = backups.is_empty();
        let state = if self.session.destination().is_none() {
            "Nothing is sent anywhere yet.".to_owned()
        } else if self.session.sending() {
            "Sending…".to_owned()
        } else if let Some(why) = self.session.send_failed() {
            format!("Not sent: {why}")
        } else if let Some(sent) = &sent {
            match backups.first() == Some(sent) {
                true => "The newest backup is there.".to_owned(),
                false => "An older backup is there; the newest is not yet.".to_owned(),
            }
        } else {
            "Nothing of this project is there yet.".to_owned()
        };
        let rows = backups.into_iter().enumerate().map(|(i, path)| {
            let ago = format!("{} ago", since(backup::age(&path).as_secs() / 60));
            let when = path.file_name().map_or_else(Default::default, |n| {
                n.to_string_lossy().replacen('_', " ", 1)
            });
            let there = sent.as_ref() == Some(&path);
            look.row(i == 0)
                .child(div().flex_1().text_sm().child(when))
                .when(there, |d| d.child(look.note("on the server")))
                .child(look.note(ago).w(px(80.)).text_right())
                .child(
                    Button::new(("restore", i))
                        .outline()
                        .small()
                        .disabled(busy)
                        .label("Open a copy")
                        .tooltip("Make a project of its own from this backup; this project stays")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let path = path.clone();
                            this.work(cx, move |s| s.restore(&path));
                        })),
                )
        });
        let rows: Vec<_> = rows.collect();
        let head = h_flex()
            .items_start()
            .gap_4()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(look.heading("Backups", "One is made every hour while the map changes."))
                    .child(more(
                        1,
                        "How long they are kept",
                        "One an hour for 4 hours, then one every 2 hours up to 12, one a day up to a week, and after that \
                         one a week. A backup takes room only for the files that changed since the one before.",
                        self.unfolded[1],
                        look,
                        cx,
                    )),
            )
            .child(
                Button::new("back-up")
                    .primary()
                    .icon(IconName::Archive)
                    .label("Back up now")
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, _, cx| {
                        let session = this.session.clone();
                        this.work(cx, move |_| session.backup().map(|_| ()))
                    })),
            );
        let elsewhere = v_flex()
            .gap_2()
            .child(look.note("Copy on another computer, for when this disk fails"))
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().child(Input::new(&self.destination_input)))
                    .child(
                        Button::new("destination")
                            .outline()
                            .label("Save")
                            .on_click(cx.listener(|this, _, _, cx| this.set_destination(cx))),
                    )
                    .child(
                        Button::new("send")
                            .outline()
                            .label("Send now")
                            .disabled(self.session.sending())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.session.send_in_background();
                                cx.notify();
                            })),
                    ),
            )
            .child(look.note(state))
            .child(look.note(
                "Once a day the newest backup of this project is copied there over SSH, in the place of the copy before. \
                 It needs rsync on both computers and a login with a key, without a password question. Leave empty to \
                 send nothing.",
            ));
        v_flex()
            .gap_4()
            .child(head)
            .child(look.card().children(rows).when(none, |d| {
                d.child(look.row(true).child(look.note("There are none yet.")))
            }))
            .child(elsewhere)
    }

    /// Saving, a copy of the project, and the BeamNG level.
    fn project_section(&mut self, look: Look, cx: &mut Context<Self>) -> Div {
        let settings = self.session.settings();
        let minutes = settings.as_ref().map_or(5, |s| s.autosave_minutes);
        let busy = self.busy();
        let choices = AUTOSAVE_CHOICES.map(|m| {
            let label = match m {
                0 => "Off".into(),
                m => SharedString::from(format!("{m} min")),
            };
            (m, label)
        });
        let autosave = segmented("autosave", &choices, minutes, cx, |this, minutes, cx| {
            this.work(cx, move |s| s.set_autosave(minutes))
        });
        let line = |first: bool, title: &'static str, about: &'static str| {
            look.row(first).child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_sm().child(title))
                    .child(look.note(about)),
            )
        };
        let card = look
            .card()
            .child(line(true, "Autosave", "Ctrl+S saves at once").child(autosave))
            .child(
                line(
                    false,
                    "Duplicate",
                    "Go on in a copy of this project; this one stays as last saved",
                )
                .child(
                    Button::new("duplicate")
                        .small()
                        .outline()
                        .disabled(busy)
                        .label("Duplicate project")
                        .on_click(cx.listener(|this, _, _, cx| {
                            let name = this.session.name().unwrap_or_default();
                            this.work(cx, move |s| s.duplicate(&format!("{name} copy")));
                        })),
                ),
            )
            .child(
                line(false, "Export", "Write the BeamNG level to a folder").child(
                    Button::new("export")
                        .small()
                        .outline()
                        .disabled(busy)
                        .label("Export level…")
                        .on_click(cx.listener(|this, _, _, cx| {
                            let level = this.session.settings().map_or("level".into(), |s| s.level);
                            this.pick_new(level, cx, |this, to, cx| {
                                this.work(cx, move |s| s.export(&to, None, false).map(|_| ()))
                            });
                        })),
                ),
            );
        v_flex()
            .gap_4()
            .child(look.heading("Project", "Saving, a copy, and the level for the game."))
            .child(card)
    }

    fn renew_user(&mut self, name: &str, cx: &mut Context<Self>) {
        if let Err(e) = self.session.renew_user(name) {
            self.session.say(format!("Failed: {e:#}"));
        }
        cx.notify();
    }

    fn remove_user(&mut self, name: &str, cx: &mut Context<Self>) {
        if let Err(e) = self.session.remove_user(name) {
            self.session.say(format!("Failed: {e:#}"));
        }
        cx.notify();
    }
}
