//! A download of tiles as the window shows it: in the title bar, in the middle of a map that is still empty, and on the Config page.

use std::time::Duration;

use gpui::{prelude::FluentBuilder as _, *};
use gpui_component::{
    ActiveTheme as _, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    popover::Popover,
    progress::Progress,
    v_flex,
};

use super::Editor;
use crate::checkout::{Download, Stage};
use crate::online::names;

fn title(d: &Download) -> String {
    let what = match &d.tiles[..] {
        [one] => format!("tile {}", one.short()),
        all => format!("{} tiles", all.len()),
    };
    match d.stage {
        Stage::Asking | Stage::Getting { .. } => format!("Getting {what}"),
        Stage::Adding => format!("Putting {what} in the map"),
    }
}

/// None while it is not known how much there is to do.
fn percent(d: &Download) -> Option<u64> {
    match d.stage {
        Stage::Getting { done, all, .. } if all > 0 => Some(done.min(all) * 100 / all),
        _ => None,
    }
}

/// `118 of 286 MB`.
fn amount(d: &Download) -> Option<String> {
    const MB: u64 = 1 << 20;
    const GB: u64 = 1 << 30;
    let Stage::Getting { done, all, .. } = d.stage else { return None };
    Some(match all {
        GB.. => format!("{:.1} of {:.1} GB", done as f64 / GB as f64, all as f64 / GB as f64),
        _ => format!("{:.0} of {} MB", done as f64 / MB as f64, all.div_ceil(MB)),
    })
}

/// How long the rest takes when it goes on as it went; None until that says something.
fn left(done: u64, all: u64, took: Duration) -> Option<String> {
    if done == 0 || took < Duration::from_secs(3) {
        return None;
    }
    let seconds = took.as_secs_f64() * all.saturating_sub(done) as f64 / done as f64;
    let tens = (seconds / 10.0).ceil().max(1.0) * 10.0;
    Some(match tens < 60.0 {
        true => format!("about {tens:.0} s left"),
        false => format!("about {:.0} min left", (seconds / 60.0).round().max(1.0)),
    })
}

fn time_left(d: &Download) -> Option<String> {
    let Stage::Getting { done, all, since } = d.stage else { return None };
    left(done, all, since.elapsed())
}

fn bar(id: &'static str, d: &Download) -> Progress {
    let bar = Progress::new(id).accessibility_label(title(d));
    match percent(d) {
        Some(percent) => bar.value(percent as f32),
        None => bar.loading(true),
    }
}

/// As wide with one digit as with three, so that what is beside it stays in its place.
fn number(d: &Download) -> Option<Div> {
    let percent = percent(d)?;
    Some(div().flex_none().w(px(32.)).text_right().child(format!("{percent}%")))
}

impl Editor {
    /// In the title bar, so that it can be seen in every view. A click shows the rest.
    pub(super) fn download_button(&self, d: &Download, cx: &mut Context<Self>) -> Popover {
        const NAMED: usize = 3;
        let button = Button::new("download-button").ghost().small().selected(self.download_open).child(
            h_flex()
                .gap_2()
                .text_xs()
                .child(title(d))
                .child(div().w(px(96.)).child(bar("download-bar", d).xsmall()))
                .children(number(d)),
        );
        let how: Vec<String> = [amount(d), time_left(d)].into_iter().flatten().collect();
        let how = how.join(" · ");
        let some = &d.tiles[..d.tiles.len().min(NAMED)];
        let which = match d.tiles.len() - some.len() {
            0 => names(some),
            more => format!("{} and {more} more", names(some)),
        };
        let me = cx.entity();
        Popover::new("download")
            .anchor(Anchor::TopRight)
            .trigger(button)
            .open(self.download_open)
            .on_open_change(move |open, window, cx| {
                me.update(cx, |this, cx| {
                    this.download_open = *open;
                    if !*open {
                        // The keys fly again.
                        window.focus(&this.focus, cx);
                    }
                    cx.notify();
                })
            })
            .content(move |_, _, cx| {
                v_flex()
                    .w(px(280.))
                    .gap_1()
                    .text_xs()
                    .when(!how.is_empty(), |d| d.child(how.clone()))
                    .child(div().text_color(cx.theme().muted_foreground).child(which.clone()))
            })
    }

    /// What the card in the middle of an empty map says while tiles come in.
    pub(super) fn download_card(&self, card: Div, d: &Download, cx: &App) -> Div {
        let muted = cx.theme().muted_foreground;
        let note = || div().text_xs().text_color(muted);
        card.child(h_flex().w_full().justify_between().child(title(d)).children(number(d)))
            .child(bar("download-first", d).small())
            .children(amount(d).map(|amount| {
                note().w_full().flex().justify_between().child(amount).children(time_left(d))
            }))
            .child(note().w_full().child("What came in is kept, also when it stops halfway."))
    }

    /// Takes the place of the button that begins one.
    pub(super) fn download_line(&self, d: &Download) -> Div {
        h_flex()
            .flex_none()
            .gap_3()
            .text_xs()
            .children(amount(d))
            .child(div().w(px(120.)).child(bar("download-config", d).xsmall()))
            .children(number(d))
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use shared::grid::Place;

    use super::{amount, left, percent, title};
    use crate::checkout::{Download, Stage};

    const MB: u64 = 1 << 20;

    fn download(tiles: usize, stage: Stage) -> Download {
        let tiles = (0..tiles).map(|i| format!("{}-10641", 16981 + i).parse::<Place>().unwrap());
        Download { tiles: tiles.collect(), stage }
    }

    fn getting(done: u64, all: u64) -> Stage {
        Stage::Getting { done, all, since: Instant::now() }
    }

    #[test]
    fn says_what_comes_in_and_how_much() {
        let some = download(12, getting(118 * MB, 286 * MB));
        assert_eq!(title(&some), "Getting 12 tiles");
        assert_eq!((percent(&some), amount(&some).unwrap().as_str()), (Some(41), "118 of 286 MB"));
        let whole = download(80, getting(700 * MB, 1946 * MB));
        assert_eq!(amount(&whole).unwrap(), "0.7 of 1.9 GB");
        assert_eq!(title(&download(1, Stage::Asking)), "Getting tile MJ61");
        let adding = download(2, Stage::Adding);
        assert_eq!((title(&adding).as_str(), percent(&adding)), ("Putting 2 tiles in the map", None));
        assert_eq!(percent(&download(1, getting(0, 0))), None);
    }

    #[test]
    fn the_time_left_follows_from_the_speed_so_far() {
        let after = |seconds, done| left(done, 100, Duration::from_secs(seconds));
        assert_eq!(after(2, 50), None);
        assert_eq!(after(60, 0), None);
        assert_eq!(after(30, 50).unwrap(), "about 30 s left");
        assert_eq!(after(30, 100).unwrap(), "about 10 s left");
        assert_eq!(after(55, 50).unwrap(), "about 1 min left");
        assert_eq!(after(60, 20).unwrap(), "about 4 min left");
    }
}
