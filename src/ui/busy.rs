//! Loading indicators shared by every view that waits on the database.
//!
//! A spinner turns a bare "Loading…" line into something that visibly moves,
//! and the words stay beside it: motion is never the only cue that work is in
//! flight, the same rule colour follows elsewhere.

use gpui_kit::component::skeleton::Skeleton;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{ActiveTheme, Sizable, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{App, Context, Hsla, SharedString, Task, div};
use std::time::{Duration, Instant};

/// A small spinner in the muted foreground colour.
pub fn spinner(cx: &App) -> Spinner {
    Spinner::new().xsmall().color(cx.theme().muted_foreground)
}

/// A spinner followed by `text`, both in `color`.
pub fn busy_label(text: impl Into<SharedString>, color: Hsla) -> impl IntoElement {
    h_flex()
        .gap_1p5()
        .items_center()
        .text_color(color)
        .child(Spinner::new().xsmall().color(color))
        .child(div().child(text.into()))
}

/// How long work has been in flight, for the words beside a spinner:
/// `None` for the first second, so a fast query never flashes a counter,
/// then `12 s`, then `3 min 05 s`.
pub fn elapsed_label(elapsed: Duration) -> Option<String> {
    let seconds = elapsed.as_secs();
    match seconds {
        0 => None,
        1..60 => Some(format!("{seconds} s")),
        _ => Some(format!("{} min {:02} s", seconds / 60, seconds % 60)),
    }
}

/// `text` with the elapsed time after it, once there is one to show:
/// `Running… 12 s`.
pub fn with_elapsed(text: &str, elapsed: Option<Duration>) -> String {
    match elapsed.and_then(elapsed_label) {
        Some(elapsed) => format!("{text} {elapsed}"),
        None => text.to_string(),
    }
}

/// The clock behind a live elapsed counter.
///
/// A view calls [`ElapsedTicker::track`] from its `render` with whether its
/// work is in flight. While it is, the ticker repaints the view once a
/// second; once it is not, the pending repaint is dropped, so nothing keeps
/// drawing when nothing is running. The spinner beside the number is the
/// kit's, which follows *Reduce motion*; the number itself is text and
/// always updates.
#[derive(Default)]
pub struct ElapsedTicker {
    /// When the work in flight was first seen.
    since: Option<Instant>,
    /// When the pending repaint is due; a render at or past it schedules
    /// the next one.
    due: Option<Instant>,
    /// The pending repaint. Dropping it cancels it.
    tick: Option<Task<()>>,
}

impl ElapsedTicker {
    /// Note that work has just started, so the count runs from now even if
    /// the view is not drawn until later, and a run that follows another
    /// with no idle frame between them starts from zero.
    pub fn start(&mut self) {
        self.since = Some(Instant::now());
    }

    /// Follow `busy`, and say how long the work has been in flight.
    pub fn track<T: 'static>(&mut self, busy: bool, cx: &mut Context<T>) -> Option<Duration> {
        if !busy {
            self.since = None;
            self.due = None;
            self.tick = None;
            return None;
        }
        let now = Instant::now();
        let since = *self.since.get_or_insert(now);
        if self.due.is_none_or(|due| now >= due) {
            self.due = Some(now + TICK);
            self.tick = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(TICK).await;
                this.update(cx, |_, cx| cx.notify()).ok();
            }));
        }
        Some(now - since)
    }

    /// Whether a repaint is still scheduled.
    #[cfg(test)]
    pub fn is_ticking(&self) -> bool {
        self.tick.is_some()
    }
}

/// How often a running counter repaints.
const TICK: Duration = Duration::from_secs(1);

/// `rows` grey bars of varied width standing in for a list that has not
/// arrived yet.
pub fn skeleton_rows(rows: usize) -> impl IntoElement {
    // Widths are fixed rather than random so a reload does not reshuffle them.
    const WIDTHS: [f32; 5] = [0.8, 0.6, 0.7, 0.5, 0.65];
    v_flex().gap_2().px_1().children((0..rows).map(|ix| {
        Skeleton::new()
            .h_3()
            .rounded_sm()
            .w(gpui_kit::relative(WIDTHS[ix % WIDTHS.len()]))
    }))
}

/// Bars standing in for a chart that has not arrived yet: columns of varied
/// height rising from a shared baseline, filling the space the chart will.
pub fn skeleton_chart() -> impl IntoElement {
    // Fixed heights, as in `skeleton_rows`, so a reload does not reshuffle.
    const HEIGHTS: [f32; 10] = [0.45, 0.7, 0.55, 0.85, 0.6, 0.4, 0.75, 0.5, 0.65, 0.35];
    h_flex()
        .size_full()
        .gap_2()
        .px_2()
        .items_end()
        .children(HEIGHTS.iter().map(|height| {
            Skeleton::new()
                .flex_1()
                .h(gpui_kit::relative(*height))
                .rounded_sm()
        }))
}

/// A header row and `rows` rows of `columns` cells standing in for a data
/// grid that has not arrived yet, each cell a bar of varied width.
pub fn skeleton_grid(rows: usize, columns: usize) -> impl IntoElement {
    const WIDTHS: [f32; 5] = [0.8, 0.55, 0.7, 0.45, 0.65];
    v_flex()
        .size_full()
        .gap_3()
        .p_2()
        .children((0..=rows).map(move |row| {
            h_flex().gap_3().children((0..columns).map(move |column| {
                // The header row is a little taller and darker than the body.
                let bar = Skeleton::new()
                    .h(if row == 0 {
                        gpui_kit::px(14.)
                    } else {
                        gpui_kit::px(10.)
                    })
                    .rounded_sm()
                    .w(gpui_kit::relative(WIDTHS[(row + column) % WIDTHS.len()]));
                div()
                    .flex_1()
                    .min_w_0()
                    .child(if row == 0 { bar } else { bar.secondary() })
            }))
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_counter_waits_a_second_then_counts() {
        assert_eq!(elapsed_label(Duration::from_millis(400)), None);
        assert_eq!(
            elapsed_label(Duration::from_millis(1200)).as_deref(),
            Some("1 s")
        );
        assert_eq!(
            elapsed_label(Duration::from_secs(59)).as_deref(),
            Some("59 s")
        );
        assert_eq!(
            elapsed_label(Duration::from_secs(185)).as_deref(),
            Some("3 min 05 s")
        );
        assert_eq!(with_elapsed("Running…", None), "Running…");
        assert_eq!(
            with_elapsed("Running…", Some(Duration::from_secs(12))),
            "Running… 12 s"
        );
    }
}
