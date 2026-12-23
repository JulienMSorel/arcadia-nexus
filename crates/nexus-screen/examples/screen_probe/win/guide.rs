//! The terminal: explains each step, runs the temporary service and
//! always removes it, and shows the result.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use windows::core::{BOOL, PCWSTR};
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::CreateDirectoryW;
use windows::Win32::System::Console::{SetConsoleCtrlHandler, CTRL_BREAK_EVENT, CTRL_C_EVENT};
use windows::Win32::System::Diagnostics::Debug::Beep;

use super::capture::{Capture, Screen};
use super::helper::{self, WAIT_BACK, WAIT_LOCK, WAIT_UAC};
use super::window::{Window, AREA};
use super::{code, service, system, wide, Shared};
use crate::cli::Lang;
use crate::facts::{Answer, Facts};
use crate::report::render;
use crate::texts::{note, Texts};

const RESULT: &str = "screen-probe-result.txt";
const PICTURES: &str = "screen-probe-pictures";
const PICTURE_NAMES: [&str; 6] = [
    "1-normal.bmp",
    "2-uac.bmp",
    "3-lock.bmp",
    "4-lock-field.bmp",
    "5-lock-typed.bmp",
    "6-lock-deleted.bmp",
];
/// How long the test waits for Enter.
const WAIT_ENTER: Duration = Duration::from_secs(180);

static CANCEL: AtomicBool = AtomicBool::new(false);
static CLEANED: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn on_ctrl(event: u32) -> BOOL {
    CANCEL.store(true, SeqCst);
    if event != CTRL_C_EVENT && event != CTRL_BREAK_EVENT {
        // The window is closing: Windows ends this process when this
        // function returns, or after 5 seconds. The service notices then
        // and removes itself.
        let until = Instant::now() + Duration::from_millis(4500);
        while !CLEANED.load(SeqCst) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    true.into()
}

fn cancelled() -> bool {
    CANCEL.load(SeqCst)
}

fn say(text: &str) {
    println!("\n{text}");
}

// ---------------------------------------------------------- `local`

pub fn local(lang: Lang) -> i32 {
    let t = Texts::new(lang);
    say(t.measuring);
    let mut facts = Facts::default();
    system::describe(&mut facts);
    facts.answer("system", false);
    let measured = std::thread::spawn(move || -> Result<Facts, String> {
        let window = Window::open();
        let screen = Screen::main().map_err(|e| code(&e))?;
        let mut capture = Capture::new(&screen);
        helper::describe(&screen, &mut facts);
        capture.first_picture(Duration::from_secs(5))?;
        helper::speed(&screen, &mut capture, &mut facts);
        drop(window);
        Ok(facts)
    })
    .join()
    .unwrap_or(Err("panic".into()));
    match measured {
        Ok(facts) => {
            println!("\n{}", render(&facts, lang));
            println!("{}", t.not_elevated_reminder);
            0
        }
        Err(why) => {
            eprintln!("{}: {why}", t.failed);
            1
        }
    }
}

// ---------------------------------------------------------- `clean`

pub fn clean(lang: Lang) -> i32 {
    let t = Texts::new(lang);
    if !system::is_elevated() {
        eprintln!("{}", t.need_admin);
        return 1;
    }
    println!("{}", t.cleaning);
    let mut ok = true;
    if let Err(why) = service::remove() {
        eprintln!("{why}");
        ok = false;
    }
    ok &= remove_folder(&shared_folder());
    ok &= delete_pictures(Path::new(PICTURES));
    println!("{}", if ok { t.cleaned } else { t.clean_failed });
    i32::from(!ok)
}

fn shared_folder() -> PathBuf {
    let base = std::env::var_os("ProgramData").unwrap_or("C:\\ProgramData".into());
    PathBuf::from(base).join(service::NAME)
}

/// The helper may need a moment to end and let go of its program.
fn remove_folder(folder: &Path) -> bool {
    for _ in 0..50 {
        match std::fs::remove_dir_all(folder) {
            Ok(()) => return true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return true,
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
    false
}

/// Deletes the probe's pictures and nothing else that may be there.
fn delete_pictures(folder: &Path) -> bool {
    for name in PICTURE_NAMES {
        let _ = std::fs::remove_file(folder.join(name));
    }
    let _ = std::fs::remove_dir(folder);
    PICTURE_NAMES.iter().all(|name| !folder.join(name).exists())
}

/// Creates the folder the processes share. Only SYSTEM and administrators
/// can open it: the service runs its program from there as SYSTEM.
fn create_folder(folder: &Path) -> Result<(), String> {
    let access = wide("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)");
    let name = wide(&folder.display().to_string());
    unsafe {
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(access.as_ptr()),
            SDDL_REVISION_1,
            &mut descriptor,
            None,
        )
        .map_err(|e| code(&e))?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: false.into(),
        };
        // Fails when it already exists, so nobody can prepare it for us.
        let created = CreateDirectoryW(PCWSTR(name.as_ptr()), Some(&attributes));
        LocalFree(Some(HLOCAL(descriptor.0)));
        created.map_err(|e| code(&e))
    }
}

// ------------------------------------------------------------- `run`

/// Whatever happens, dropping it removes the service and its folder.
struct Installed {
    shared: Shared,
    t: &'static Texts,
}

impl Installed {
    fn new(t: &'static Texts) -> Result<Installed, String> {
        let folder = shared_folder();
        // Leftovers of a test that was interrupted.
        service::remove()?;
        if !remove_folder(&folder) {
            return Err(t.clean_failed.into());
        }
        create_folder(&folder)?;
        let installed = Installed {
            shared: Shared(folder.clone()),
            t,
        };
        let program = folder.join("screen_probe.exe");
        std::env::current_exe()
            .and_then(|own| std::fs::copy(own, &program))
            .map_err(|e| format!("copy, error {}", e.raw_os_error().unwrap_or(0)))?;
        service::install(&program, &folder)?;
        let until = Instant::now() + Duration::from_secs(20);
        while !installed.shared.has("ready") {
            if let Some(failed) = installed.shared.read("failed") {
                return Err(failed.get("error").unwrap_or("?").into());
            }
            if cancelled() || Instant::now() > until {
                return Err(t.no_answer.into());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(installed)
    }
}

impl Drop for Installed {
    fn drop(&mut self) {
        let _ = self.shared.write("stop", &Facts::default());
        let removed = service::remove();
        let ok = remove_folder(self.shared.path()) && removed.is_ok();
        CLEANED.store(true, SeqCst);
        say(if ok {
            self.t.cleaned
        } else {
            self.t.clean_failed
        });
    }
}

/// Lines typed by the person, read on a thread so that waiting for one can
/// end by time or Ctrl+C.
struct Lines(Receiver<String>);

impl Lines {
    fn new() -> Lines {
        let (tell, told) = mpsc::channel();
        std::thread::spawn(move || {
            for line in std::io::stdin().lines() {
                if line.map(|l| tell.send(l)).is_err() {
                    break;
                }
            }
        });
        Lines(told)
    }

    /// `None`: Ctrl+C, or nobody answered.
    fn ask(&self, question: &str) -> Option<String> {
        // Enter pressed too early must not answer the next question.
        while self.0.try_recv().is_ok() {}
        println!("\n>> {question}");
        let until = Instant::now() + WAIT_ENTER;
        while !cancelled() && Instant::now() < until {
            match self.0.recv_timeout(Duration::from_millis(100)) {
                Ok(line) => return Some(line),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    // Ctrl+C can end the reading before it is noted here.
                    std::thread::sleep(Duration::from_millis(300));
                    return None;
                }
            }
        }
        None
    }
}

/// Why the test ended before the end.
enum Ended {
    Cancelled,
    NobodyThere,
}

pub fn run(lang: Lang) -> i32 {
    let t = Texts::new(lang);
    if !system::is_elevated() {
        eprintln!("{}", t.need_admin);
        return 1;
    }
    if system::own_session() != system::console_session() {
        eprintln!("{}", t.not_console);
        return 1;
    }
    unsafe {
        let _ = SetConsoleCtrlHandler(Some(on_ctrl), true);
    }
    let lines = Lines::new();
    say(t.intro);
    if lines.ask(t.press_enter_start).is_none() {
        println!(
            "{}",
            if cancelled() {
                t.cancelled
            } else {
                t.skipped_no_enter
            }
        );
        CLEANED.store(true, SeqCst);
        return 1;
    }

    let mut facts = Facts::default();
    system::describe(&mut facts);
    facts.answer("system", true);
    say(t.starting);
    let installed = match Installed::new(t) {
        Ok(installed) => installed,
        Err(why) => {
            eprintln!("{}: {why}", t.helper_not_started);
            CLEANED.store(true, SeqCst);
            return 1;
        }
    };
    let ended = steps(&installed, &lines, t, &mut facts).err();
    match ended {
        Some(Ended::Cancelled) => say(t.cancelled),
        Some(Ended::NobodyThere) => say(t.skipped_no_enter),
        None => say(t.cleaning),
    }
    drop(installed);

    if let Some(Ended::Cancelled) = ended {
        // Whoever stops it does not want to answer more questions.
        let gone = delete_pictures(Path::new(PICTURES));
        println!(
            "{}",
            if gone {
                t.pictures_deleted
            } else {
                t.pictures_not_deleted
            }
        );
        return 1;
    }
    // The file is for the docs, so it is always in English.
    say(&render(&facts, lang));
    match std::fs::write(RESULT, render(&facts, Lang::En)) {
        Ok(()) => println!("{} {RESULT}", t.result_saved),
        Err(_) => eprintln!("{}", t.result_not_saved),
    }
    offer_to_delete(&lines, t);
    i32::from(ended.is_some())
}

fn offer_to_delete(lines: &Lines, t: &Texts) {
    let folder = Path::new(PICTURES);
    if !folder.exists() {
        return;
    }
    say(t.pictures_there);
    let answer = lines.ask(t.pictures_question).unwrap_or_default();
    let delete = ["d", "b"].contains(&answer.trim().to_lowercase().as_str());
    println!(
        "{}",
        match delete {
            true if delete_pictures(folder) => t.pictures_deleted,
            true => t.pictures_not_deleted,
            false => t.pictures_kept,
        }
    );
}

fn steps(
    installed: &Installed,
    lines: &Lines,
    t: &'static Texts,
    facts: &mut Facts,
) -> Result<(), Ended> {
    let enter = |question: &str| match lines.ask(question) {
        Some(_) => Ok(()),
        None if cancelled() => Err(Ended::Cancelled),
        None => Err(Ended::NobodyThere),
    };
    let work = Duration::from_secs(60);

    say(t.step_normal);
    enter(t.press_enter_next)?;
    let window = Window::open();
    let mut asked = Facts::default();
    asked.set("step", "normal");
    asked.set("window", window.as_ref().map_or(0, |w| w.handle));
    asked.set("left", AREA.left);
    asked.set("top", AREA.top);
    let mut answer = step(installed, 1, asked, "", work, t)?;
    if let Some(window) = &window {
        // Only the window knows whether the click and the keys arrived.
        if answer.answered("normal.clicked") == Answer::Yes {
            answer.answer("normal.click", window.clicks() > 0);
        }
        if answer.answered("normal.typed") == Answer::Yes {
            answer.answer("normal.keyboard", window.ones() >= 3);
        }
    }
    drop(window);
    let hangs = no_answer(&answer);
    facts.merge(answer);
    if hangs {
        return Ok(());
    }

    say(t.step_uac);
    if facts.answered("uac.secure_desktop") == Answer::No {
        say(t.uac_not_dimmed);
    }
    enter(t.press_enter_next)?;
    let mut asked = Facts::default();
    asked.set("step", "uac");
    let limit = WAIT_UAC + WAIT_BACK + work;
    let answer = step(installed, 2, asked, t.waiting_uac, limit, t)?;
    let hangs = no_answer(&answer);
    facts.merge(answer);
    if hangs {
        return Ok(());
    }

    say(t.step_lock);
    enter(t.press_enter_next)?;
    let mut asked = Facts::default();
    asked.set("step", "lock");
    let limit = WAIT_LOCK + WAIT_BACK + work;
    facts.merge(step(installed, 3, asked, t.waiting_lock, limit, t)?);
    Ok(())
}

/// The helper hangs or is gone: the next steps would only wait for nothing.
fn no_answer(answer: &Facts) -> bool {
    answer.get("error") == Some("no_answer")
}

/// Asks the helper for one step and waits for its answer.
fn step(
    installed: &Installed,
    number: u32,
    asked: Facts,
    waiting: &str,
    limit: Duration,
    t: &Texts,
) -> Result<Facts, Ended> {
    let shared = &installed.shared;
    let _ = std::fs::remove_file(shared.path().join("state"));
    let _ = shared.write(&format!("step-{number}"), &asked);
    let begin = Instant::now();
    let person = if number == 2 { WAIT_UAC } else { WAIT_LOCK };
    let mut beeped = false;
    let mut answer = loop {
        if cancelled() {
            println!();
            return Err(Ended::Cancelled);
        }
        if let Some(answer) = shared.read(&format!("done-{number}")) {
            break answer;
        }
        if begin.elapsed() > limit || shared.has("stop") {
            let mut failed = Facts::default();
            failed.set("error", "no_answer");
            break failed;
        }
        let state = shared.read("state");
        let state = state.as_ref().and_then(|s| s.get("state")).unwrap_or("");
        if state == "finished" && !beeped {
            beeped = true;
            unsafe {
                let _ = Beep(880, 200);
                std::thread::sleep(Duration::from_millis(150));
                let _ = Beep(880, 200);
            }
        }
        let line = if state == "waiting" && !waiting.is_empty() {
            let left = person.saturating_sub(begin.elapsed()).as_secs();
            format!("{waiting}: {left} {}", t.seconds_left)
        } else {
            format!("{} ({} s)", t.working, begin.elapsed().as_secs())
        };
        print!("\r{line:<60}");
        let _ = std::io::stdout().flush();
        std::thread::sleep(Duration::from_millis(200));
    };
    println!();
    collect_pictures(shared.path());
    match answer.get("error").map(str::to_string) {
        Some(why) => {
            let why = format!("step_failed:{why}");
            println!("{}", note(t, &why));
            let place = ["normal", "uac", "lock"][number as usize - 1];
            answer.note(&format!("{place}.notes"), &why);
        }
        None => println!("{}", t.step_done),
    }
    Ok(answer)
}

/// Moves the helper's pictures to the folder the person is in.
fn collect_pictures(from: &Path) {
    let to = Path::new(PICTURES);
    for name in PICTURE_NAMES {
        let Ok(bytes) = std::fs::read(from.join(name)) else {
            continue;
        };
        let _ = std::fs::create_dir_all(to);
        let _ = std::fs::write(to.join(name), bytes);
        let _ = std::fs::remove_file(from.join(name));
    }
}
