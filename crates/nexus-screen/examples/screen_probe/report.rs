//! The result as plain text (pure). It holds nothing that identifies the
//! person or the PC: only what is listed here is ever printed.

use crate::cli::Lang;
use crate::facts::{Answer, Facts};
use crate::texts::{note, Texts};

/// "Windows 11 Pro 25H2 (build 26200.1234)" from the registry's values.
/// (`ProductName` still says "Windows 10" on Windows 11.)
pub fn windows_name(edition: &str, version: &str, build: u32, revision: u32) -> String {
    let edition = match edition {
        "Core" | "CoreSingleLanguage" | "CoreCountrySpecific" => "Home",
        "Professional" => "Pro",
        "ProfessionalWorkstation" => "Pro for Workstations",
        other => other,
    };
    let number = if build >= 22000 { 11 } else { 10 };
    format!("Windows {number} {edition} {version} (build {build}.{revision})")
}

/// "84 ms", or each one with its desktop when there were several.
pub fn recoveries(times: &[(String, u128)]) -> String {
    match times {
        [] => "0 ms".into(),
        [(_, ms)] => format!("{ms} ms"),
        many => many
            .iter()
            .map(|(desktop, ms)| format!("{desktop} {ms} ms"))
            .collect::<Vec<_>>()
            .join(", "),
    }
}

const PLACES: [&str; 3] = ["normal", "uac", "lock"];

/// The questions: fact name, and the places where it is asked.
const QUESTIONS: [(&str, [bool; 3]); 6] = [
    ("picture", [true, true, true]),
    // On the lock screen: with the sign-in field in view.
    ("field_picture", [false, false, true]),
    ("mouse", [true, true, true]),
    // On a UAC prompt nothing is clicked, on purpose.
    ("click", [true, false, true]),
    ("keyboard", [true, true, true]),
    ("field", [false, false, true]),
];

pub fn render(facts: &Facts, lang: Lang) -> String {
    let t = Texts::new(lang);
    let mut out = format!("{}\n\n", t.r_title);
    let get = |key: &str| facts.get(key).unwrap_or("?").to_string();
    let mut line = |label: &str, value: String| out.push_str(&format!("- {label}: {value}\n"));
    line(t.r_windows, get("windows"));
    line(t.r_gpu, get("gpu"));
    line(t.r_screen, get("screen"));
    let system = facts.answered("system") == Answer::Yes;
    line(
        t.r_run_as,
        if system { t.r_system } else { t.r_user }.to_string(),
    );
    if system {
        line(t.r_uac, answer(t, facts.answered("uac.secure_desktop")));
        out.push('\n');
        out.push_str(&answers(t, facts));
    }
    out.push_str(&format!("\n{}\n\n", t.r_speed));
    out.push_str(&speed(t, facts));
    out.push_str(&format!("\n{}\n", t.r_method));
    out
}

fn answer(t: &Texts, a: Answer) -> String {
    match a {
        Answer::Yes => t.yes,
        Answer::No => t.no,
        Answer::Unclear => t.unclear,
        Answer::NotTested => t.not_tested,
    }
    .to_string()
}

fn answers(t: &Texts, facts: &Facts) -> String {
    let mut rows = vec![vec![
        t.r_question.to_string(),
        t.r_normal.into(),
        t.r_uac_column.into(),
        t.r_lock.into(),
    ]];
    let row = |label: &str, cell: &dyn Fn(usize, &str) -> String| {
        let mut row = vec![label.to_string()];
        row.extend(PLACES.iter().enumerate().map(|(i, p)| cell(i, p)));
        row
    };
    rows.push(row(t.r_desktop, &|_, p| {
        facts.get(&format!("{p}.desktop")).unwrap_or("-").into()
    }));
    let labels = [
        t.r_picture,
        t.r_field_picture,
        t.r_mouse_moves,
        t.r_click,
        t.r_keyboard,
        t.r_field,
    ];
    for ((name, asked), label) in QUESTIONS.iter().zip(labels) {
        rows.push(row(label, &|i, p| {
            if asked[i] {
                answer(t, facts.answered(&format!("{p}.{name}")))
            } else {
                "-".into()
            }
        }));
    }
    for (label, name) in [
        (t.r_recover_in, "recover_in"),
        (t.r_recover_out, "recover_out"),
    ] {
        rows.push(row(label, &|_, p| {
            facts.get(&format!("{p}.{name}")).unwrap_or("-").into()
        }));
    }
    let mut out = table(&rows);
    for (place, title) in PLACES.iter().zip([t.r_normal, t.r_uac_column, t.r_lock]) {
        for code in facts.notes(&format!("{place}.notes")) {
            out.push_str(&format!("\n{} ({title}): {}", t.r_notes, note(t, code)));
        }
    }
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

fn speed(t: &Texts, facts: &Facts) -> String {
    let ms = |key: &str| {
        facts
            .number::<f64>(key)
            .map_or("?".to_string(), |v| format!("{v:.1} ms"))
    };
    let mut rows = vec![
        vec![t.r_question.to_string(), t.r_value.to_string()],
        vec![
            t.r_fps.to_string(),
            facts
                .number::<f64>("fps")
                .map_or(t.not_tested.to_string(), |v| format!("{v:.0}")),
        ],
        vec![t.r_copy.to_string(), ms("copy.average")],
    ];
    for (title, key) in [(t.r_hw, "hw"), (t.r_sw, "sw")] {
        let k = |name: &str| format!("{key}.{name}");
        let Some(name) = facts.get(&k("name")) else {
            let why = facts.get(&k("error")).unwrap_or(t.r_none);
            rows.push(vec![title.to_string(), why.to_string()]);
            continue;
        };
        rows.push(vec![title.to_string(), name.to_string()]);
        rows.push(vec![
            format!("- {}", t.r_low_latency),
            answer(t, facts.answered(&k("low_latency"))),
        ]);
        if let Some(error) = facts.get(&k("error")) {
            rows.push(vec![format!("- {}", t.failed), error.to_string()]);
            continue;
        }
        for (label, name) in [
            (t.r_average, "average"),
            (t.r_worst, "worst"),
            (t.r_first, "first"),
        ] {
            rows.push(vec![format!("- {label}"), ms(&k(name))]);
        }
        if let Some(size) = facts.get(&k("size")) {
            rows.push(vec![format!("- {}", t.r_size), format!("{size} KB")]);
        }
    }
    if let Some(others) = facts.get("hw.others") {
        rows.push(vec![t.r_others.to_string(), others.to_string()]);
    }
    table(&rows)
}

/// A Markdown table that also lines up as plain text. The first row is the
/// heading.
fn table(rows: &[Vec<String>]) -> String {
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    let width = |c: usize| {
        rows.iter()
            .filter_map(|r| r.get(c))
            .map(|cell| cell.chars().count())
            .max()
            .unwrap_or(0)
    };
    let widths: Vec<usize> = (0..columns).map(width).collect();
    let mut out = String::new();
    for (i, row) in rows.iter().enumerate() {
        for (cell, w) in row.iter().zip(&widths) {
            let cell = cell.replace('|', "/");
            out.push_str(&format!("| {cell:<w$} "));
        }
        out.push_str("|\n");
        if i == 0 {
            for w in &widths {
                out.push_str(&format!("|{}", "-".repeat(w + 2)));
            }
            out.push_str("|\n");
        }
    }
    out
}

/// Average, worst (without the first) and first of the times of a series,
/// in milliseconds. The first picture is apart: it is a key frame and the
/// encoder is still warming up.
pub fn times(ms: &[f64]) -> Option<(f64, f64, f64)> {
    let (first, rest) = ms.split_first()?;
    if rest.is_empty() {
        return None;
    }
    let average = rest.iter().sum::<f64>() / rest.len() as f64;
    let worst = rest.iter().copied().fold(0.0, f64::max);
    Some((average, worst, *first))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Facts {
        let mut f = Facts::from_text(
            "windows=Windows 11 Pro 25H2 (build 26200.1)\ngpu=Card\nscreen=1920x1080\n\
             system=yes\nuac.secure_desktop=yes\nnormal.desktop=Default\nuac.desktop=Winlogon\n\
             normal.picture=yes\nuac.picture=yes\nuac.keyboard=yes\nlock.field=no\n\
             uac.recover_in=84 ms\nfps=59.6\ncopy.average=1.25\nhw.name=Encoder|X\n\
             hw.low_latency=yes\nhw.average=3.21\nhw.worst=9\nhw.first=20\n\
             sw.error=0x80004005\n",
        );
        f.note("lock.notes", "escape_reacted");
        f.note("lock.notes", "picture_error:0x887A0026");
        f
    }

    #[test]
    fn windows_names() {
        assert_eq!(
            windows_name("Professional", "25H2", 26200, 7),
            "Windows 11 Pro 25H2 (build 26200.7)"
        );
        assert_eq!(
            windows_name("Core", "22H2", 19045, 5000),
            "Windows 10 Home 22H2 (build 19045.5000)"
        );
        assert!(windows_name("Education", "", 22631, 1).contains("Education"));
    }

    #[test]
    fn times_the_capture_was_gone() {
        let on = |name: &str, ms| (name.to_string(), ms);
        assert_eq!(recoveries(&[]), "0 ms");
        assert_eq!(recoveries(&[on("Winlogon", 84)]), "84 ms");
        assert_eq!(
            recoveries(&[on("Default", 5), on("Winlogon", 84)]),
            "Default 5 ms, Winlogon 84 ms"
        );
    }

    #[test]
    fn whole_result() {
        let text = render(&sample(), Lang::En);
        for part in [
            "- Graphics card: Card",
            "Winlogon",
            "84 ms",
            "| 60 ",
            "1.2 ms",
            "Encoder/X",
            "3.2 ms",
            "0x80004005",
            "Notes (Lock screen): Esc did react",
            "capture error (0x887A0026)",
        ] {
            assert!(text.contains(part), "{part} missing in\n{text}");
        }
        let field = text
            .lines()
            .find(|l| l.contains("PIN field takes"))
            .unwrap();
        let cells: Vec<&str> = field.split('|').map(str::trim).collect();
        assert_eq!(cells[2..5], ["-", "-", "no"]);
        let click = text.lines().find(|l| l.contains("Click")).unwrap();
        let cells: Vec<&str> = click.split('|').map(str::trim).collect();
        assert_eq!(cells[2..5], ["not tested", "-", "not tested"]);
    }

    #[test]
    fn spanish_result() {
        let text = render(&sample(), Lang::Es);
        assert!(text.contains("Pantalla de bloqueo") && text.contains("sin probar"));
    }

    #[test]
    fn local_result_has_only_the_speed() {
        let text = render(&Facts::from_text("fps=30\n"), Lang::En);
        assert!(!text.contains("UAC") && text.contains("own account"));
        assert!(text.contains("none"));
    }

    #[test]
    fn tables_line_up() {
        let text = render(&sample(), Lang::Es);
        let rows: Vec<usize> = text
            .lines()
            .filter(|l| l.starts_with('|'))
            .take(9)
            .map(|l| l.chars().count())
            .collect();
        assert!(rows.windows(2).all(|w| w[0] == w[1]), "{rows:?}\n{text}");
    }

    #[test]
    fn times_leave_the_first_apart() {
        assert_eq!(times(&[50.0, 2.0, 4.0]), Some((3.0, 4.0, 50.0)));
        assert_eq!(times(&[50.0]), None);
        assert_eq!(times(&[]), None);
    }
}
