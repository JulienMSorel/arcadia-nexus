//! Closing the app for good. With transfers left it asks first; then the
//! queue ends on a thread of its own (it may take 3 seconds) while the
//! window is already gone.

use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::{Duration, Instant};

use eframe::egui::{self, Id, Ui};

use super::{dialogs, Button, Cx, State};
use crate::files::explorer::queue::{quit_question, unfinished, Unfinished};
use crate::gui::files::Look;

/// After this the app closes even if the queue did not end.
const AT_MOST: Duration = Duration::from_secs(6);

#[derive(Default)]
pub enum Quit {
    #[default]
    No,
    /// The question is on the screen, and was drawn so many times.
    Asking(u8),
    Ending {
        queue: Option<Receiver<()>>,
        since: Instant,
    },
}

impl Quit {
    pub fn is_ending(&self) -> bool {
        matches!(self, Quit::Ending { .. })
    }
}

/// What to do now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    /// Nothing.
    Stay,
    /// The question must be seen: bring the window.
    Show,
    /// The app is closing: hide the window and the tray icon.
    Hide,
    /// The process can end.
    Exit,
}

fn left(s: &State) -> Option<Unfinished> {
    unfinished(s.ex.queue.items().iter().map(|i| &i.view))
}

/// The person wants to close the app.
pub fn ask(s: &mut State) -> Next {
    match s.quit {
        Quit::Ending { .. } => Next::Stay,
        _ if left(s).is_some() => {
            s.quit = Quit::Asking(0);
            Next::Show
        }
        _ => end(s),
    }
}

/// Closes without a question.
pub fn end(s: &mut State) -> Next {
    if !matches!(s.quit, Quit::Ending { .. }) {
        s.quit = Quit::Ending {
            queue: s.ex.queue.stop(),
            since: Instant::now(),
        };
    }
    Next::Hide
}

/// Every frame.
pub fn poll(s: &mut State) -> Next {
    match &s.quit {
        Quit::No => Next::Stay,
        // They ended while the question was open: what was asked for can
        // simply happen.
        Quit::Asking(_) if left(s).is_none() => end(s),
        Quit::Asking(_) => Next::Stay,
        Quit::Ending { queue, since } => {
            let running = queue
                .as_ref()
                .is_some_and(|q| q.try_recv() == Err(TryRecvError::Empty));
            if running && since.elapsed() < AT_MOST {
                Next::Stay
            } else {
                Next::Exit
            }
        }
    }
}

/// The question, over whichever screen is open.
pub fn show(s: &mut State, cx: &Cx, ui: &mut Ui) -> Next {
    let (Quit::Asking(drawn), Some(left)) = (&s.quit, left(s)) else {
        return Next::Stay;
    };
    let drawn = *drawn;
    let (title, body) = quit_question(cx.t, left);
    let mut answer = None;
    let closed = dialogs::modal(cx, ui, Id::unique("explorer-quit"), 460.0, |ui| {
        dialogs::title(cx, ui, &title);
        dialogs::paragraph(cx, ui, &body);
        let (stay, go) = (cx.t("files.quit.stay"), cx.t("files.quit.confirm"));
        let buttons = [Button::new(&stay), Button::new(&go).look(Look::DangerFill)];
        answer = dialogs::answers(cx, ui, "quit", &buttons, drawn < dialogs::FRESH);
    });
    match answer {
        Some(1) => end(s),
        _ if closed || answer.is_some() => {
            s.quit = Quit::No;
            Next::Stay
        }
        _ => {
            s.quit = Quit::Asking(drawn.saturating_add(1));
            Next::Stay
        }
    }
}

/// While closing, the answer of the queue is looked for this often.
pub fn repaint(s: &State, ctx: &egui::Context) {
    if matches!(s.quit, Quit::Ending { .. }) {
        ctx.request_repaint_after(Duration::from_millis(50));
    }
}
