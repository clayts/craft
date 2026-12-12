//! Where the window has been: the places it went from, as by going to a
//! definition, following a link or opening a file, to go back to, and those
//! it went back from, to go forward to again, by the header bar's buttons,
//! Alt+Left and Alt+Right, the mouse's side buttons, or swiping two fingers
//! across the touchpad.

use std::cell::{Cell, RefCell};

use adw::prelude::*;
use adw::subclass::prelude::*;
use gtk::{gdk, gio, glib};

use super::{Tab, Window};
use crate::editor::iter_at;

/// How many places are kept each way.
const LIMIT: usize = 100;

/// How far two fingers swipe across the touchpad, beyond where the view
/// under them can scroll no further, to go back or forward.
const SWIPE: f64 = 160.0;

/// How long a pause, in milliseconds, between scrolls on the touchpad ends
/// a swipe, should the touchpad not say that the fingers lifted.
const SWIPE_PAUSE: u32 = 300;

/// A place in a file: where in it, if it is text, kept by a mark while the
/// file is open, so that it follows edits, and by line and column too, for
/// once it is closed.
pub struct Place {
    file: gio::File,
    /// The line and column, from 0, as they were when it was left.
    at: Option<(i32, i32)>,
    mark: Option<(glib::WeakRef<gtk::TextBuffer>, gtk::TextMark)>,
}

impl Place {
    /// Where the cursor is in `tab`, or for an image, the image, unless it
    /// is a new document never typed in, or shows changes.
    fn of(tab: &Tab) -> Option<Self> {
        match tab {
            Tab::Editor(editor) if !tab.is_blank() => {
                let buffer = editor.buffer();
                let cursor = editor.cursor();
                let mark = buffer.create_mark(None, &cursor, true);
                Some(Self {
                    file: editor.file(),
                    at: Some((cursor.line(), cursor.line_offset())),
                    mark: Some((buffer.upcast_ref::<gtk::TextBuffer>().downgrade(), mark)),
                })
            }
            Tab::Viewer(viewer) => Some(Self {
                file: viewer.file(),
                at: None,
                mark: None,
            }),
            Tab::Editor(_) | Tab::Diff(_) => None,
        }
    }

    /// The mark, while the buffer it is in is still about.
    fn mark(&self) -> Option<(gtk::TextBuffer, &gtk::TextMark)> {
        let (buffer, mark) = self.mark.as_ref()?;
        let buffer = buffer.upgrade()?;
        (!mark.is_deleted()).then_some((buffer, mark))
    }

    /// Its line and column, from 0, where the mark is now, if it is still
    /// about.
    fn line_and_column(&self) -> Option<(i32, i32)> {
        match self.mark() {
            Some((buffer, mark)) => {
                let iter = buffer.iter_at_mark(mark);
                Some((iter.line(), iter.line_offset()))
            }
            None => self.at,
        }
    }

    /// Whether it is on the same line of the same file as `other`.
    fn is_near(&self, other: &Self) -> bool {
        self.file.equal(&other.file)
            && self.line_and_column().map(|(line, _)| line)
                == other.line_and_column().map(|(line, _)| line)
    }

    /// Where it is in `buffer`: at its mark, if that is in `buffer`, or else
    /// at its line and column, or as near as `buffer` has.
    fn iter_in(&self, buffer: &gtk::TextBuffer) -> gtk::TextIter {
        if let Some((marked, mark)) = self.mark()
            && &marked == buffer
        {
            return buffer.iter_at_mark(mark);
        }
        let (line, column) = self.at.unwrap_or_default();
        iter_at(buffer, line, column)
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        if let Some((buffer, mark)) = self.mark() {
            buffer.delete_mark(mark);
        }
    }
}

/// A window's places to go back and forward to.
#[derive(Default)]
pub struct History {
    back: RefCell<Vec<Place>>,
    forward: RefCell<Vec<Place>>,
    /// How many trips back or forward are under way, while which the tabs
    /// selected are not places gone from.
    travelling: Cell<u32>,
    /// The tab selected last, to be gone from as another is selected.
    shown: glib::WeakRef<gtk::Widget>,
    /// The two fingers swiping across the touchpad.
    swipe: RefCell<Swipe>,
    /// Where the pointer is over the window, as scrolls do not say.
    pointer: Cell<Option<(f64, f64)>>,
}

impl History {
    /// Remembers `place` as one gone from, to go back to, forgetting those
    /// gone back from.
    fn leave(&self, place: Place) {
        if self.travelling.get() > 0 {
            return;
        }
        self.forward.borrow_mut().clear();
        push(&mut self.back.borrow_mut(), place);
    }

    /// The places to go to, back or else forward, and to keep for the other
    /// way.
    fn ways(&self, back: bool) -> (&RefCell<Vec<Place>>, &RefCell<Vec<Place>>) {
        if back {
            (&self.back, &self.forward)
        } else {
            (&self.forward, &self.back)
        }
    }

    /// Whether there is anywhere to go back to, or else forward to.
    fn can_go(&self, back: bool) -> bool {
        !self.ways(back).0.borrow().is_empty()
    }
}

/// Puts `place` on top of `places`, in place of the top one if it is on the
/// same line, keeping no more than [`LIMIT`].
fn push(places: &mut Vec<Place>, place: Place) {
    if places.last().is_some_and(|last| last.is_near(&place)) {
        places.pop();
    }
    places.push(place);
    if places.len() > LIMIT {
        places.remove(0);
    }
}

/// Where the selected tab is, if it is anywhere to come back to.
fn here(win: &Window) -> Option<Place> {
    Place::of(&win.current_tab()?)
}

/// Remembers where the selected tab is, as the window goes elsewhere.
pub fn leave(win: &Window) {
    if let Some(place) = here(win) {
        win.imp().history.leave(place);
        update(win);
    }
}

/// Goes back to the last place gone from, or if not `back`, forward to the
/// last gone back from.
pub fn go(win: &Window, back: bool) {
    let imp = win.imp();
    let history = &imp.history;
    let here = here(win);
    let (from, to) = history.ways(back);
    // Not where the window is, nor a new document since closed.
    let place = std::iter::from_fn(|| from.borrow_mut().pop()).find(|place| {
        here.as_ref().is_none_or(|here| !here.is_near(place))
            && (!is_untitled(&place.file) || win.select(&place.file).is_some())
    });
    let Some(place) = place else {
        update(win);
        return;
    };
    if let Some(here) = here {
        push(&mut to.borrow_mut(), here);
    }
    update(win);
    history.travelling.set(history.travelling.get() + 1);
    let weak = win.downgrade();
    glib::spawn_future_local(async move {
        let tab = Window::open_tab(&weak, place.file.clone(), true).await;
        let Some(win) = weak.upgrade() else {
            return;
        };
        let history = &win.imp().history;
        history.travelling.set(history.travelling.get() - 1);
        match tab {
            Some(Tab::Editor(editor)) => {
                let iter = place.iter_in(editor.buffer().upcast_ref());
                editor.reveal(&iter, &iter);
                editor.grab_focus();
            }
            Some(tab) => {
                tab.widget().grab_focus();
            }
            None => {}
        }
        // The tab selected is where the window is now.
        history
            .shown
            .set(win.current_tab().as_ref().map(Tab::widget));
        update(&win);
    });
}

/// Whether `file` is the stand-in for a new document's file.
fn is_untitled(file: &gio::File) -> bool {
    file.uri_scheme().as_deref() == Some("untitled")
}

/// Shows the back and forward buttons while there is anywhere to go, each
/// enabled while there is somewhere to go its way.
fn update(win: &Window) {
    let imp = win.imp();
    let (back, forward) = (imp.history.can_go(true), imp.history.can_go(false));
    win.action_set_enabled("win.go-back", back);
    win.action_set_enabled("win.go-forward", forward);
    imp.back_button.set_visible(back || forward);
    imp.forward_button.set_visible(back || forward);
}

/// Makes the back and forward buttons for the header bar.
pub fn set_up_buttons(back: &gtk::Button, forward: &gtk::Button) {
    back.set_icon_name("go-previous-symbolic");
    back.set_tooltip_text(Some("Back"));
    back.set_action_name(Some("win.go-back"));
    forward.set_icon_name("go-next-symbolic");
    forward.set_tooltip_text(Some("Forward"));
    forward.set_action_name(Some("win.go-forward"));
}

/// Has `win` remember where it goes from as another tab is selected, and
/// go back and forward with the mouse's side buttons and by swiping across
/// the touchpad.
pub fn connect(win: &Window) {
    let imp = win.imp();
    imp.tabs.connect_selected_page_notify(glib::clone!(
        #[weak]
        win,
        move |tabs| {
            let history = &win.imp().history;
            let left = history.shown.upgrade();
            let selected = tabs.selected_page().map(|page| page.child());
            history.shown.set(selected.as_ref());
            let Some(left) = left.filter(|_| history.travelling.get() == 0) else {
                return;
            };
            let Some(place) = Place::of(&Tab::of_widget(&left)) else {
                return;
            };
            // Unless the tab left is closing, or going to another window, as
            // only shows once it has gone.
            glib::idle_add_local_once(glib::clone!(
                #[weak]
                win,
                move || {
                    let tabs = &win.imp().tabs;
                    let open = (0..tabs.n_pages()).any(|n| tabs.nth_page(n).child() == left);
                    if open {
                        win.imp().history.leave(place);
                        update(&win);
                    }
                }
            ));
        }
    ));
    // New documents closed are nowhere to go back to.
    imp.tabs.connect_page_detached(glib::clone!(
        #[weak]
        win,
        move |_, _, _| {
            glib::idle_add_local_once(glib::clone!(
                #[weak]
                win,
                move || {
                    let history = &win.imp().history;
                    for places in [&history.back, &history.forward] {
                        places.borrow_mut().retain(|place| {
                            !is_untitled(&place.file) || win.editor_for(&place.file).is_some()
                        });
                    }
                    update(&win);
                }
            ));
        }
    ));

    // The mouse's back and forward buttons.
    let click = gtk::GestureClick::builder()
        .button(0)
        .propagation_phase(gtk::PropagationPhase::Capture)
        .build();
    click.connect_pressed(glib::clone!(
        #[weak]
        win,
        move |click, _, _, _| {
            let back = match click.current_button() {
                8 => true,
                9 => false,
                _ => return,
            };
            click.set_state(gtk::EventSequenceState::Claimed);
            go(&win, back);
        }
    ));
    win.add_controller(click);

    let motion = gtk::EventControllerMotion::new();
    motion.set_propagation_phase(gtk::PropagationPhase::Capture);
    let follow = move |win: &Window, x: f64, y: f64| win.imp().history.pointer.set(Some((x, y)));
    motion.connect_enter(glib::clone!(
        #[weak]
        win,
        move |_, x, y| follow(&win, x, y)
    ));
    motion.connect_motion(glib::clone!(
        #[weak]
        win,
        move |_, x, y| follow(&win, x, y)
    ));
    motion.connect_leave(glib::clone!(
        #[weak]
        win,
        move |_| win.imp().history.pointer.set(None)
    ));
    win.add_controller(motion);

    let scroll = gtk::EventControllerLegacy::new();
    scroll.set_propagation_phase(gtk::PropagationPhase::Capture);
    scroll.connect_event(glib::clone!(
        #[weak]
        win,
        #[upgrade_or]
        glib::Propagation::Proceed,
        move |_, event| swiped(&win, event)
    ));
    win.add_controller(scroll);
    update(win);
}

/// Where two fingers swiping across the touchpad have got to.
#[derive(Default)]
enum Swipe {
    /// No fingers are on the touchpad, or not yet scrolling.
    #[default]
    Idle,
    /// Scrolling but not to go back or forward: up or down, or where there
    /// is room to scroll across, or nowhere to go, until the fingers lift.
    Ignored { time: u32 },
    /// Going back, or else forward, once they have gone far enough.
    Going {
        back: bool,
        distance: f64,
        time: u32,
    },
    /// Gone, until the fingers lift.
    Gone { time: u32 },
}

/// What to make of a scroll on the touchpad.
#[derive(Debug, PartialEq)]
enum Step {
    /// Leave it to what is under the fingers.
    Pass,
    /// Take it, as part of a swipe.
    Take,
    /// Take it, and go back, or else forward.
    Go { back: bool },
}

impl Swipe {
    /// Follows the fingers as they scroll by `dx` and `dy` at `time`, or
    /// lift, if `lifted`. A swipe starts across, to the right, as a scroll
    /// to the left, to go back if `starts(true)` says it can, or the other
    /// way to go forward if `starts(false)` does.
    fn step(
        &mut self,
        time: u32,
        (dx, dy): (f64, f64),
        lifted: bool,
        starts: impl FnOnce(bool) -> bool,
    ) -> Step {
        // A swipe ends as the fingers lift, or else after a pause.
        let last = match *self {
            Self::Idle => None,
            Self::Ignored { time } | Self::Going { time, .. } | Self::Gone { time } => Some(time),
        };
        if last.is_some_and(|last| time.wrapping_sub(last) > SWIPE_PAUSE) {
            *self = Self::Idle;
        }
        if lifted {
            let taken = matches!(self, Self::Going { .. } | Self::Gone { .. });
            *self = Self::Idle;
            return if taken { Step::Take } else { Step::Pass };
        }
        if let Self::Idle = self {
            // Only scrolling across, if at all, starts a swipe or not.
            if dx == 0.0 {
                return Step::Pass;
            }
            let back = dx < 0.0;
            *self = if dx.abs() > dy.abs() && starts(back) {
                Self::Going {
                    back,
                    distance: 0.0,
                    time,
                }
            } else {
                Self::Ignored { time }
            };
        }
        match self {
            Self::Going {
                back,
                distance,
                time: last,
            } => {
                *last = time;
                *distance += if *back { -dx } else { dx };
                if *distance < SWIPE {
                    return Step::Take;
                }
                let back = *back;
                *self = Self::Gone { time };
                Step::Go { back }
            }
            Self::Gone { time: last } => {
                *last = time;
                Step::Take
            }
            Self::Ignored { time: last } => {
                *last = time;
                Step::Pass
            }
            Self::Idle => Step::Pass,
        }
    }
}

/// Goes back or forward as two fingers swipe across the touchpad, as in
/// Firefox: to the right to go back, as the view under them can scroll no
/// further left, or to the left to go forward, as it can scroll no further
/// right. Returns whether the scrolling is taken for it.
fn swiped(win: &Window, event: &gdk::Event) -> glib::Propagation {
    let Some(scroll) = event.downcast_ref::<gdk::ScrollEvent>() else {
        return glib::Propagation::Proceed;
    };
    if scroll.direction() != gdk::ScrollDirection::Smooth
        || event.device().map(|device| device.source()) != Some(gdk::InputSource::Touchpad)
    {
        return glib::Propagation::Proceed;
    }
    let history = &win.imp().history;
    let step =
        history
            .swipe
            .borrow_mut()
            .step(event.time(), scroll.deltas(), scroll.is_stop(), |back| {
                history.can_go(back)
                    && (history.pointer.get()).is_some_and(|(x, y)| at_edge(win, x, y, back))
            });
    match step {
        Step::Pass => glib::Propagation::Proceed,
        Step::Take => glib::Propagation::Stop,
        Step::Go { back } => {
            go(win, back);
            glib::Propagation::Stop
        }
    }
}

/// Whether what is at `x`, `y` in `win` can scroll no further left, if
/// `back`, or else right.
fn at_edge(win: &Window, x: f64, y: f64, back: bool) -> bool {
    let Some(picked) = win.pick(x, y, gtk::PickFlags::DEFAULT) else {
        return true;
    };
    let Some(scrolled) = picked
        .ancestor(gtk::ScrolledWindow::static_type())
        .and_downcast::<gtk::ScrolledWindow>()
    else {
        return true;
    };
    let across = scrolled.hadjustment();
    if back {
        across.value() <= across.lower() + 0.5
    } else {
        across.value() >= across.upper() - across.page_size() - 0.5
    }
}

/// Has the places in `old`, or in a file in it, follow it to `new`.
pub fn moved(win: &Window, old: &gio::File, new: &gio::File) {
    let history = &win.imp().history;
    for places in [&history.back, &history.forward] {
        for place in places.borrow_mut().iter_mut() {
            if place.file.equal(old) {
                place.file = new.clone();
            } else if let Some(path) = old.relative_path(&place.file) {
                place.file = new.resolve_relative_path(path);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{SWIPE, SWIPE_PAUSE, Step, Swipe};

    /// The steps taken as fingers scroll by `deltas`, 10 ms apart, then
    /// lift, as `starts` says swipes can start.
    fn steps(deltas: &[(f64, f64)], starts: fn(bool) -> bool) -> Vec<Step> {
        let mut swipe = Swipe::default();
        let mut time = 1000;
        let mut steps: Vec<Step> = (deltas.iter())
            .map(|&delta| {
                time += 10;
                swipe.step(time, delta, false, starts)
            })
            .collect();
        steps.push(swipe.step(time + 10, (0.0, 0.0), true, starts));
        steps
    }

    #[test]
    fn swiping_right_far_enough_goes_back_once() {
        let deltas = vec![(-SWIPE / 3.0, 0.0); 5];
        assert_eq!(
            steps(&deltas, |_| true),
            [
                Step::Take,
                Step::Take,
                Step::Go { back: true },
                Step::Take,
                Step::Take,
                Step::Take,
            ]
        );
    }

    #[test]
    fn swiping_left_goes_forward() {
        let deltas = [(SWIPE, 2.0)];
        assert_eq!(
            steps(&deltas, |back| !back),
            [Step::Go { back: false }, Step::Take]
        );
    }

    #[test]
    fn swiping_short_goes_nowhere() {
        let deltas = [(-SWIPE / 2.0, 0.0), (SWIPE / 4.0, 0.0)];
        assert_eq!(
            steps(&deltas, |_| true),
            [Step::Take, Step::Take, Step::Take]
        );
    }

    #[test]
    fn scrolling_where_swipes_cannot_start_is_left_alone() {
        // Room to scroll left, or nowhere to go back to.
        let deltas = vec![(-SWIPE, 0.0); 3];
        assert!(
            steps(&deltas, |_| false)
                .iter()
                .all(|step| *step == Step::Pass)
        );
        // Up and down, even where swipes could start, and across after.
        let deltas = [(-1.0, 5.0), (-SWIPE, 0.0), (-SWIPE, 0.0)];
        assert!(
            steps(&deltas, |_| true)
                .iter()
                .all(|step| *step == Step::Pass)
        );
    }

    #[test]
    fn scrolling_only_up_or_down_first_leaves_the_swipe_to_come() {
        let deltas = [(0.0, 3.0), (-SWIPE, 1.0)];
        assert_eq!(
            steps(&deltas, |_| true),
            [Step::Pass, Step::Go { back: true }, Step::Take]
        );
    }

    #[test]
    fn a_pause_starts_a_new_swipe() {
        let mut swipe = Swipe::default();
        assert_eq!(
            swipe.step(0, (-SWIPE, 0.0), false, |_| true),
            Step::Go { back: true }
        );
        assert_eq!(swipe.step(10, (-SWIPE, 0.0), false, |_| true), Step::Take);
        let later = 10 + SWIPE_PAUSE + 1;
        assert_eq!(
            swipe.step(later, (-SWIPE, 0.0), false, |_| true),
            Step::Go { back: true }
        );
    }
}
