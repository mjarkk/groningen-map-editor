//! The Config page: how agents connect, the tiles and who is at work in them, and saving and export.

use gpui::{prelude::FluentBuilder as _, *};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    scroll::ScrollableElement as _,
    v_flex,
};
use gpui_kit_assets::IconName;

use shared::grid::Place;

use super::{Editor, SAVE_KEYS, Watching, dot, segmented};
use crate::model::now;
use crate::online::{Shown, color_of};
use crate::render::Camera;
use crate::update;

const AUTOSAVE_CHOICES: [u32; 6] = [0, 1, 2, 5, 10, 30];

#[derive(Clone, Copy, Default, PartialEq)]
pub(super) enum Section {
    #[default]
    Connect,
    Tiles,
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

/// How long ago, shortly: `12 min`.
fn since(minutes: u64) -> String {
    match minutes {
        0..60 => format!("{minutes} min"),
        60..1440 => format!("{} h", minutes / 60),
        _ => format!("{} days", minutes / 1440),
    }
}

impl Editor {
    pub(super) fn config_view(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let look = Look::of(cx);
        let section = self.section;
        let all = self.session.online.overview();
        let claimed = all.tiles.values().filter(|t| t.claim.is_some()).count();
        let entries = [
            (Section::Connect, "Connect agent", None),
            (Section::Tiles, "Tiles", (claimed > 0).then(|| format!("{claimed} claimed"))),
            (Section::Project, "Map", None),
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
            Section::Tiles => self.tiles_section(look, cx),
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
        let address = self.address.clone();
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
                "Reachable from this computer only. Everybody runs this program on their own computer; the server keeps their maps the same.",
            ))
    }

    /// Connects Claude Code on this computer.
    pub(super) fn command(&self) -> String {
        let address = &self.address;
        format!("claude mcp add --transport http groningen-map {address}")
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

    fn fly_to_tile(&mut self, place: Place, cx: &mut Context<Self>) {
        let Some(tile) = place.tile() else { return };
        let [sw, _, ne, _] = tile.outline().map(|p| p.map(|v| v as f32));
        self.camera = Camera::above((sw[0] + ne[0]) / 2.0, (sw[1] + ne[1]) / 2.0, 0.0, (ne[1] - sw[1]) * 1.3);
        (self.follow, self.flown, self.bordered) = (None, None, true);
        self.watch(Watching::Map, cx);
    }

    /// Who is there, which tiles are claimed, and what was published lately.
    fn tiles_section(&mut self, look: Look, cx: &mut Context<Self>) -> Div {
        const LATEST: usize = 15;
        let online = &self.session.online;
        let all = online.overview();
        let danger = cx.theme().danger;
        let state = match &all.problem {
            _ if all.me.is_empty() => look.note("This map does not come from the server."),
            Some(why) => look.note(format!("The server does not answer: {why}")).text_color(danger),
            None => look.note(format!("Signed in as {} at {}", all.me, all.url)),
        };
        let present = online.present();
        let present = match present.is_empty() {
            true => "Nobody else has the map open.".to_owned(),
            false => format!("Also here: {}", present.join(", ")),
        };
        let there = all.tiles.values().filter(|t| t.version > 0).count();
        let current = |t: &&Shown| t.version > 0 && t.here == Some(t.version);
        let current = all.tiles.values().filter(current).count();
        let by_itself = self.session.settings().is_none_or(|s| s.new_versions);
        let coming = if by_itself { crate::follow::newer(&all).len() } else { 0 };
        let (to_get, about) = match by_itself {
            true => (
                there - current - coming,
                "New versions come by themselves, and once most tiles are here new tiles too. Claiming a tile also gets it, with the tiles around it",
            ),
            false => (there - current, "Claiming a tile also gets it, with the tiles around it"),
        };
        let get = look
            .row(true)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_sm().child(format!("{current} of {there} tiles are here in their latest version")))
                    .child(look.note(about)),
            )
            .map(|d| match online.download() {
                Some(download) => d.child(self.download_line(&download)),
                None if to_get > 0 => d.child(self.fetch_button("fetch-all", format!("Fetch {to_get}")).small().outline()),
                None => d,
            });
        let refresh = (!all.me.is_empty()).then(|| {
            let about = "Loads every tile again and repairs damaged files, for when something looks wrong. What you claimed or changed stays as it is";
            look.row(false)
                .child(v_flex().flex_1().min_w_0().child(div().text_sm().child("Refresh all tiles")).child(look.note(about)))
                .child(
                    Button::new("refresh-all")
                        .small()
                        .outline()
                        .label("Refresh all")
                        .disabled(self.busy() || all.problem.is_some())
                        .on_click(cx.listener(|this, _, _, cx| this.work(cx, |s| s.refresh_tiles()))),
                )
        });
        let show = |id: &'static str, i: usize, place: Place, cx: &mut Context<Self>| {
            Button::new((id, i))
                .small()
                .ghost()
                .label("Show")
                .disabled(place == Place::Base)
                .on_click(cx.listener(move |this, _, _, cx| this.fly_to_tile(place, cx)))
        };
        let line = |first: bool, place: Place, title: String, note: String| {
            look.row(first)
                .child(div().flex_none().w(px(110.)).text_sm().child(place.to_string()))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(div().text_sm().truncate().child(title))
                        .child(look.note(note).truncate()),
                )
        };
        let claims = all.tiles.iter().filter_map(|(p, t)| Some((*p, t, t.claim.as_ref()?)));
        let mut claims: Vec<_> = claims.collect();
        claims.sort_by_key(|(p, _, c)| (!all.is_mine(c), c.by.clone(), *p));
        let mut rows = vec![];
        for (i, (place, t, c)) in claims.into_iter().enumerate() {
            let left = online.ends(c).saturating_sub(now()).div_ceil(60);
            let changed = if t.touched && all.is_mine(c) { "changed here, not published yet · " } else { "" };
            let note = format!("{changed}ends in {left} min without work");
            let title = match &c.note {
                Some(note) => format!("{}: {note}", c.by),
                None => c.by.clone(),
            };
            let row = line(i == 0, place, title, note);
            rows.push(row.child(dot(color_of(&c.by))).child(show("show-claim", i, place, cx)));
        }
        // Work whose claim ran out is still here and would be forgotten.
        let left = all.tiles.iter().filter(|(_, t)| t.touched && !t.open).map(|(p, _)| *p);
        let left: Vec<Place> = left.collect();
        let left = (!left.is_empty()).then(|| {
            look.note(format!(
                "Changed here, not published, and no longer claimed: {}. Let an agent claim it again to go on.",
                crate::online::names(&left)
            ))
            .text_color(danger)
        });
        let mut latest: Vec<_> = all.tiles.iter().filter_map(|(p, t)| Some((t.at?, *p, t))).collect();
        latest.sort_by_key(|(at, p, _)| (std::cmp::Reverse(*at), *p));
        let mut published = vec![];
        for (i, (at, place, t)) in latest.into_iter().take(LATEST).enumerate() {
            let title = t.note.clone().unwrap_or_default();
            let by = t.by.as_deref().unwrap_or("somebody");
            let note = format!("version {} by {by}, {} ago", t.version, since(now().saturating_sub(at) / 60));
            published.push(line(i == 0, place, title, note).child(show("show-latest", i, place, cx)));
        }
        let none = |rows: &[Div], text: &'static str| rows.is_empty().then(|| look.row(true).child(look.note(text)));
        let (no_claims, no_versions) = (none(&rows, "Nobody has claimed a tile."), none(&published, "Nothing was published yet."));
        v_flex()
            .gap_4()
            .child(look.heading(
                "Tiles",
                "Agents claim a tile, work in it and publish it. Here you see how that goes.",
            ))
            .child(v_flex().gap_1().child(state).child(look.note(present)))
            .child(look.card().child(get).children(refresh))
            .children(left)
            .child(look.note("Claimed"))
            .child(look.card().children(no_claims).children(rows))
            .child(look.note("Published last"))
            .child(look.card().children(no_versions).children(published))
    }

    /// Saving, and the BeamNG level.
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
        let by_itself = settings.as_ref().is_none_or(|s| s.new_versions);
        let new_versions = segmented("new-versions", &[(false, "Off".into()), (true, "On".into())], by_itself, cx, |this, on, cx| {
            this.work(cx, move |s| s.set_new_versions(on))
        });
        let line = |first: bool, title: &'static str, about: &str| {
            look.row(first).child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_sm().child(title))
                    .child(look.note(about.to_owned())),
            )
        };
        let card = look
            .card()
            .child(line(true, "Autosave", &format!("On this computer only; publishing is what the others get. {SAVE_KEYS} saves at once")).child(autosave))
            .child(
                line(false, "Get new versions automatically", "As soon as others publish them; new tiles too, once most of the map is here. Never where you claimed or changed something")
                    .child(new_versions),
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
            )
            .child(
                look.row(false).child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(div().text_sm().child("Updates"))
                        .child(look.note(update::describe(&self.update))),
                ),
            );
        v_flex()
            .gap_4()
            .child(look.heading("Map", "Saving on this computer, and the level for the game."))
            .child(card)
    }
}
