//! The helper: SYSTEM, in the session on the screen. It does the three
//! steps when the terminal asks, and answers with facts.

use std::path::Path;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::{GetDC, GetDeviceCaps, ReleaseDC, VREFRESH};

use super::capture::{Arrived, Capture, Grab, Screen};
use super::desktop::input_is_secure;
use super::input::{self, Refused};
use super::{code, encode, system, Shared, LONGEST_RUN};
use crate::facts::{Answer, Facts};
use crate::keys::{Key, LOCK_SCREEN_CHARACTERS};
use crate::picture::{Picture, Quiet, Reaction, SIGN_IN};
use crate::report::recoveries;

/// How long the person has to bring up the UAC prompt and to lock the PC.
pub const WAIT_UAC: Duration = Duration::from_secs(90);
pub const WAIT_LOCK: Duration = Duration::from_secs(60);
/// How long the helper then waits for the person to be back.
pub const WAIT_BACK: Duration = Duration::from_secs(180);

/// Pictures compared by the program: wide enough to see two dots.
const COMPARE: usize = 1280;
/// Pictures kept for the person.
const KEEP: usize = 480;
/// Share of the screen that changes when the lock screen's cover lifts.
const OTHER_VIEW: f64 = 0.05;

const SECOND: Duration = Duration::from_secs(1);

pub fn run(folder: &Path) -> i32 {
    let shared = Shared(folder.to_path_buf());
    let begin = Instant::now();
    let _ = shared.write("ready", &Facts::default());
    let mut step = 1;
    while begin.elapsed() < LONGEST_RUN && !shared.has("stop") {
        let Some(asked) = shared.read(&format!("step-{step}")) else {
            std::thread::sleep(Duration::from_millis(50));
            continue;
        };
        // A new thread each time: one that never had a window can change
        // desktop.
        let on = shared.clone();
        let answer = std::thread::spawn(move || do_step(&on, &asked)).join();
        let facts = answer.unwrap_or_else(|_| {
            let mut facts = Facts::default();
            facts.set("error", "the helper stopped");
            facts
        });
        let _ = shared.write(&format!("done-{step}"), &facts);
        step += 1;
    }
    0
}

fn do_step(shared: &Shared, asked: &Facts) -> Facts {
    let mut facts = Facts::default();
    let screen = match Screen::main() {
        Ok(screen) => screen,
        Err(e) => {
            facts.set("error", code(&e));
            return facts;
        }
    };
    let step = Step {
        shared,
        screen: &screen,
    };
    let mut capture = Capture::new(&screen);
    match asked.get("step") {
        Some("normal") => step.normal(&mut capture, asked, &mut facts),
        Some("uac") => step.uac(&mut capture, &mut facts),
        Some("lock") => step.lock(&mut capture, &mut facts),
        _ => facts.set("error", "unknown step"),
    }
    facts
}

/// What the graphics card and the screen are.
pub fn describe(screen: &Screen, facts: &mut Facts) {
    facts.set("gpu", &screen.card);
    let hertz = unsafe {
        let dc = GetDC(None);
        let hertz = GetDeviceCaps(Some(dc), VREFRESH);
        ReleaseDC(None, dc);
        hertz
    };
    let (width, height) = (screen.area.right, screen.area.bottom);
    facts.set("screen", format!("{width}x{height}, {hertz} Hz"));
}

/// Capture rate, copy to memory and encoding. The probe's window must be
/// open, so the screen changes all the time.
pub fn speed(screen: &Screen, capture: &mut Capture, facts: &mut Facts) {
    let begin = Instant::now();
    let mut pictures = 0u32;
    while begin.elapsed() < 5 * SECOND {
        if let Grab::Picture = capture.grab(100) {
            pictures += 1;
        }
    }
    let rate = f64::from(pictures) / begin.elapsed().as_secs_f64();
    facts.set("fps", format!("{rate:.1}"));

    let mut spent = Duration::ZERO;
    let mut copies = 0u32;
    for _ in 0..30 {
        capture.grab(50);
        let at = Instant::now();
        if capture
            .read(|bytes, _| std::hint::black_box(bytes.to_vec()).len())
            .is_ok()
        {
            spent += at.elapsed();
            copies += 1;
        }
    }
    if copies > 0 {
        let average = spent.as_secs_f64() * 1000.0 / f64::from(copies);
        facts.set("copy.average", format!("{average:.2}"));
    }
    if let Some((texture, width, height)) = capture.latest() {
        encode::measure(screen, texture, (width, height), facts);
    }
}

/// Why the lock screen was not tried to the end.
enum Halt {
    /// Unlocked, or the test was stopped.
    Unlocked,
    NoPicture(String),
}

struct Step<'a> {
    shared: &'a Shared,
    screen: &'a Screen,
}

impl Step<'_> {
    fn stopped(&self) -> bool {
        self.shared.has("stop")
    }

    /// Tells the terminal where the step is.
    fn state(&self, state: &str) {
        let mut facts = Facts::default();
        facts.set("state", state);
        let _ = self.shared.write("state", &facts);
    }

    fn keep(&self, name: &str, picture: &Picture) {
        let file = self.shared.path().join(name);
        let _ = std::fs::write(file, picture.shrunk(KEEP).to_bmp());
    }

    /// Notes why input was not sent, except when it was not allowed any
    /// more: the caller knows why.
    fn sent(&self, place: &str, facts: &mut Facts, result: &Result<(), Refused>) {
        if let Err(Refused::ByWindows(number)) = result {
            facts.note(
                &format!("{place}.notes"),
                &format!("input_refused:0x{number:08X}"),
            );
        }
    }

    /// Moves the mouse to three points and says whether it got to all.
    fn mouse(
        &self,
        place: &str,
        facts: &mut Facts,
        allowed: &dyn Fn() -> bool,
        points: [(i32, i32); 3],
    ) {
        let mut arrived = Answer::Yes;
        for (x, y) in points {
            match input::move_to(allowed, x, y) {
                Ok(true) => {}
                Ok(false) => arrived = Answer::No,
                Err(Refused::NotAllowed) => return,
                Err(refused) => {
                    self.sent(place, facts, &Err(refused));
                    arrived = Answer::No;
                }
            }
        }
        facts.answer(&format!("{place}.mouse"), arrived);
    }

    // ------------------------------------------------- 1: normal desktop

    fn normal(&self, capture: &mut Capture, asked: &Facts, facts: &mut Facts) {
        describe(self.screen, facts);
        if let Err(why) = capture.first_picture(5 * SECOND) {
            facts.answer("normal.picture", false);
            facts.note("normal.notes", &format!("picture_error:{why}"));
            return;
        }
        facts.set("normal.desktop", capture.desktop.name().unwrap_or("?"));
        facts.answer("normal.picture", true);
        if let Ok(picture) = capture.now(KEEP) {
            self.keep("1-normal.bmp", &picture);
        }

        // Only ever into the probe's own window.
        let window = HWND(asked.number::<isize>("window").unwrap_or(0) as *mut _);
        let (left, top) = (
            asked.number("left").unwrap_or(0),
            asked.number("top").unwrap_or(0),
        );
        let here = || {
            !self.stopped()
                && input_is_secure() == Some(false)
                && system::session_locked() == Some(false)
        };
        self.mouse(
            "normal",
            facts,
            &here,
            [
                (left + 100, top + 150),
                (left + 350, top + 200),
                (left + 240, top + 150),
            ],
        );
        let over = || here() && input::cursor_over(window);
        if over() {
            facts.answer("normal.clicked", true);
            self.sent("normal", facts, &input::click(&over));
            std::thread::sleep(Duration::from_millis(400));
        }
        let typing = || here() && input::keyboard_on(window);
        if typing() {
            for _ in 0..3 {
                self.sent("normal", facts, &input::press(&typing, Key::One));
                std::thread::sleep(Duration::from_millis(80));
            }
            facts.answer("normal.typed", true);
        } else {
            facts.note("normal.notes", "no_focus");
        }
        speed(self.screen, capture, facts);
    }

    /// Waits until `wanted` and answers what the capture gives there.
    /// `false` when it did not come.
    fn enter(
        &self,
        place: &str,
        capture: &mut Capture,
        facts: &mut Facts,
        limit: Duration,
        wanted: &dyn Fn(bool) -> bool,
    ) -> bool {
        let _ = capture.first_picture(5 * SECOND);
        self.state("waiting");
        let arrived = capture.wait_for(wanted, limit, &|| self.stopped());
        if arrived == Arrived::Never {
            return false;
        }
        self.state("working");
        facts.set(
            &format!("{place}.desktop"),
            capture.desktop.name().unwrap_or("?"),
        );
        facts.answer(&format!("{place}.picture"), arrived == Arrived::Picture);
        if let Arrived::NoPicture(why) = arrived {
            facts.note(&format!("{place}.notes"), &format!("picture_error:{why}"));
        }
        true
    }

    /// Notes how long the capture was gone since the last time.
    fn recovered(&self, key: &str, capture: &mut Capture, facts: &mut Facts) {
        let times = std::mem::take(&mut capture.recovered);
        if !capture.is_gone() {
            facts.set(key, recoveries(&times));
        }
    }

    /// Waits for the normal desktop; says whether it came.
    fn leave(
        &self,
        place: &str,
        capture: &mut Capture,
        facts: &mut Facts,
        limit: Duration,
    ) -> bool {
        // After unlocking, not just while the cover is on the normal
        // desktop.
        let normal = |secure: bool| !secure && system::session_locked() != Some(true);
        let arrived = capture.wait_for(&normal, limit, &|| self.stopped());
        match arrived {
            Arrived::Never => return false,
            Arrived::Picture => {
                self.recovered(&format!("{place}.recover_out"), capture, facts);
            }
            Arrived::NoPicture(why) => {
                facts.note(&format!("{place}.notes"), &format!("picture_error:{why}"));
            }
        }
        true
    }

    // ----------------------------------------------------- 2: UAC prompt

    /// Never clicks and never approves: the mouse only moves, and the only
    /// key is Esc, which declines.
    fn uac(&self, capture: &mut Capture, facts: &mut Facts) {
        if !self.enter("uac", capture, facts, WAIT_UAC, &|secure| secure) {
            facts.note("uac.notes", "no_switch");
            return;
        }
        // The lock screen is on the secure desktop too: go on only when it
        // is not that. Every action checks this again just before. And as
        // this thread is on the prompt's desktop, Windows itself drops its
        // input should the prompt close in between.
        let still = || {
            !self.stopped()
                && input_is_secure() == Some(true)
                && system::session_locked() == Some(false)
        };
        let ready = capture.watch(Duration::from_millis(2500), &still);
        self.recovered("uac.recover_in", capture, facts);
        if ready {
            if let Ok(picture) = capture.now(KEEP) {
                self.keep("2-uac.bmp", &picture);
            }
            let points = [(0.3, 0.3), (0.7, 0.3), (0.5, 0.12)];
            let points = points.map(|(x, y)| self.screen.point(x, y));
            self.mouse("uac", facts, &still, points);
        }
        if !still() {
            let note = if self.stopped() {
                "stopped"
            } else if system::session_locked() != Some(false) {
                facts.answer("uac.picture", Answer::NotTested);
                "wrong_state"
            } else {
                "closed_by_hand"
            };
            facts.note("uac.notes", note);
            self.leave("uac", capture, facts, WAIT_BACK);
            return;
        }
        // Twice at most: a prompt that was still opening may miss the first.
        for _ in 0..2 {
            self.sent("uac", facts, &input::press(&still, Key::Escape));
            if self.leave("uac", capture, facts, 4 * SECOND) {
                facts.answer("uac.keyboard", true);
                return;
            }
        }
        facts.answer("uac.keyboard", false);
        // The person closes it.
        self.leave("uac", capture, facts, WAIT_BACK);
    }

    // ---------------------------------------------------- 3: lock screen

    fn lock(&self, capture: &mut Capture, facts: &mut Facts) {
        let locked = |_| system::session_locked() == Some(true);
        if !self.enter("lock", capture, facts, WAIT_LOCK, &locked) {
            facts.note("lock.notes", "not_locked");
            return;
        }
        let done = self.lock_screen(capture, facts);
        self.recovered("lock.recover_in", capture, facts);
        match done {
            Ok(()) => {}
            Err(Halt::NoPicture(why)) => {
                facts.note("lock.notes", &format!("picture_error:{why}"));
            }
            Err(Halt::Unlocked) if self.stopped() => facts.note("lock.notes", "stopped"),
            Err(Halt::Unlocked) => facts.note("lock.notes", "unlocked_early"),
        }
        self.state("finished");
        if !self.leave("lock", capture, facts, WAIT_BACK) {
            facts.note("lock.notes", "not_unlocked");
        }
    }

    /// The cover (clock and picture) may still be on the normal desktop;
    /// the sign-in field is always on the secure one.
    fn lock_screen(&self, capture: &mut Capture, facts: &mut Facts) -> Result<(), Halt> {
        let still = || !self.stopped() && system::session_locked() == Some(true);
        // Characters and Esc only ever go to the sign-in screen itself.
        let on_sign_in = || still() && input_is_secure() == Some(true);
        let wait = |capture: &mut Capture, ms: u64| match capture
            .watch(Duration::from_millis(ms), &still)
        {
            true => Ok(()),
            false => Err(Halt::Unlocked),
        };
        // Without a picture it ends there: nothing is typed blindly.
        let look = |capture: &mut Capture, ms: u64| {
            wait(capture, ms)?;
            capture.now(COMPARE).map_err(Halt::NoPicture)
        };

        wait(capture, 2000)?;
        let points = [(0.3, 0.3), (0.7, 0.3), (0.5, 0.2)];
        self.mouse(
            "lock",
            facts,
            &still,
            points.map(|(x, y)| self.screen.point(x, y)),
        );
        let cover = look(capture, 100)?;
        self.keep("3-lock.bmp", &cover);

        // A click lifts the cover. High up in the middle there is nothing
        // to press.
        self.sent("lock", facts, &input::click(&still));
        let looked = look(capture, 2500);
        if let Err(Halt::NoPicture(_)) = looked {
            facts.answer("lock.field_picture", false);
        }
        let mut field = looked?;
        let mut extra = 0;
        let mut on_field = true;
        if cover.changed_share(&field) > OTHER_VIEW {
            facts.answer("lock.click", true);
        } else {
            self.sent("lock", facts, &input::press(&still, Key::Space));
            // Should it have gone into the field, it is deleted below.
            extra = 1;
            field = look(capture, 2500)?;
            if cover.changed_share(&field) > OTHER_VIEW {
                facts.answer("lock.click", false);
                facts.answer("lock.keyboard", true);
                facts.note("lock.notes", "space_lifted");
            } else {
                facts.answer("lock.click", Answer::Unclear);
                facts.note("lock.notes", "cover_stayed");
                on_field = false;
            }
        }

        let cover_desktop = facts.get("lock.desktop").unwrap_or("?").to_string();
        let desktop = capture.desktop.name().unwrap_or("?").to_string();
        if desktop != cover_desktop {
            facts.set("lock.desktop", format!("{cover_desktop}, {desktop}"));
        }
        if !on_sign_in() {
            // Still on the cover: there is no field to try.
            wait(capture, 0)?;
            facts.note("lock.notes", "cover_stayed");
            return Ok(());
        }
        facts.answer("lock.field_picture", field.is_real());

        // What moves by itself, such as the blinking cursor.
        let mut frames = vec![field];
        for _ in 0..16 {
            frames.push(look(capture, 125)?);
        }
        let quiet = Quiet::new(&frames, SIGN_IN);
        self.keep("4-lock-field.bmp", &frames[0].crop(SIGN_IN));

        for _ in 0..LOCK_SCREEN_CHARACTERS {
            self.sent("lock", facts, &input::press(&on_sign_in, Key::One));
            wait(capture, 120)?;
        }
        let typed = look(capture, 700)?;
        self.keep("5-lock-typed.bmp", &typed.crop(SIGN_IN));
        for _ in 0..LOCK_SCREEN_CHARACTERS + extra {
            self.sent("lock", facts, &input::press(&on_sign_in, Key::Backspace));
            wait(capture, 120)?;
        }
        let deleted = look(capture, 700)?;
        self.keep("6-lock-deleted.bmp", &deleted.crop(SIGN_IN));

        match quiet.reaction(&typed, &deleted) {
            Reaction::TypedAndDeleted => {
                facts.answer("lock.field", true);
                facts.answer("lock.keyboard", true);
            }
            Reaction::TypedOnly => {
                // Something else may have changed at that moment.
                facts.answer("lock.field", Answer::Unclear);
                if facts.answered("lock.keyboard") == Answer::NotTested {
                    facts.answer("lock.keyboard", Answer::Unclear);
                }
                facts.note("lock.notes", "not_deleted");
            }
            Reaction::None => {
                // Without the field in view, "no" would say too much.
                facts.answer(
                    "lock.field",
                    if on_field {
                        Answer::No
                    } else {
                        Answer::Unclear
                    },
                );
                // Does any key arrive? Esc only goes back to the cover.
                self.sent("lock", facts, &input::press(&on_sign_in, Key::Escape));
                let after = look(capture, 2000)?;
                if deleted.changed_share(&after) > OTHER_VIEW {
                    facts.answer("lock.keyboard", true);
                    facts.note("lock.notes", "escape_reacted");
                } else {
                    if facts.answered("lock.keyboard") == Answer::NotTested {
                        facts.answer("lock.keyboard", false);
                    }
                    facts.note("lock.notes", "escape_ignored");
                }
            }
        }
        Ok(())
    }
}
