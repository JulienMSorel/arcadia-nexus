//! Every text the person sees, in English and Latin American Spanish.
//! Only this example keeps them outside `i18n/`.

use crate::cli::Lang;

macro_rules! texts {
    ($($name:ident: $en:expr, $es:expr;)*) => {
        pub struct Texts { $(pub $name: &'static str,)* }
        static EN: Texts = Texts { $($name: $en,)* };
        static ES: Texts = Texts { $($name: $es,)* };
        #[cfg(test)]
        const ALL: &[(&str, &str, &str)] = &[$((stringify!($name), $en, $es),)*];
    };
}

impl Texts {
    pub fn new(lang: Lang) -> &'static Texts {
        match lang {
            Lang::En => &EN,
            Lang::Es => &ES,
        }
    }
}

texts! {
    unknown_argument: "Not understood", "No se entiende";
    usage:
"Screen feasibility test (Arcadia Nexus, P4-01)

  screen_probe          the whole guided test (administrator terminal)
  screen_probe local    only the speed of capture and video: no
                        administrator, no input, no pictures
  screen_probe clean    removes what an interrupted test left behind,
                        its pictures too (administrator terminal)

  --lang en|es          language (default: the one Windows uses)",
"Prueba de viabilidad de la pantalla remota (Arcadia Nexus, P4-01)

  screen_probe          la prueba completa, paso a paso (terminal de
                        administrador)
  screen_probe local    solo la velocidad de captura y video: sin
                        administrador, sin teclas ni clics, sin imágenes
  screen_probe clean    quita lo que haya dejado una prueba interrumpida,
                        también sus imágenes (terminal de administrador)

  --lang en|es          idioma (si no se indica, el de Windows)";

    need_admin:
"This test needs an administrator terminal: open the Start menu, type
\"terminal\", choose \"Run as administrator\" and run it again there.",
"Esta prueba necesita una terminal de administrador: abre el menú Inicio,
escribe \"terminal\", elige \"Ejecutar como administrador\" y repite el
comando ahí.";
    not_console:
"This terminal is not on the PC's own screen (is this a Remote Desktop
session?). Run the test sitting at the PC.",
"Esta terminal no está en la pantalla de la propia PC (¿es una sesión de
Escritorio remoto?). Haz la prueba frente a la PC.";
    not_elevated_reminder:
"Only speed was measured. For the UAC prompt and the lock screen, run
`screen_probe` in an administrator terminal.",
"Solo se midió la velocidad. Para el aviso de UAC y la pantalla de
bloqueo, ejecuta `screen_probe` en una terminal de administrador.";

    intro:
"Screen feasibility test

It checks whether Arcadia Nexus could show and control this PC's screen
from another of your devices. It takes about 5 minutes, in 3 steps.

- It installs a temporary Windows service, ArcadiaNexusScreenProbe, and
  removes it at the end. It does not use the network.
- It never asks for your password or PIN. Never type them in this window.
- It saves small pictures OF YOUR SCREEN in the folder
  screen-probe-pictures, inside the folder you are in now. They can show
  what is open, your name and your account picture. Close anything
  private first. At the end you can delete them.
- Ctrl+C stops the test at any time and removes the service.",
"Prueba de viabilidad de la pantalla remota

Comprueba si Arcadia Nexus podría mostrar y controlar la pantalla de esta
PC desde otro de tus equipos. Toma unos 5 minutos, en 3 pasos.

- Instala un servicio temporal de Windows, ArcadiaNexusScreenProbe, y lo
  quita al final. No usa la red.
- Nunca pide tu contraseña ni tu PIN. No los escribas en esta ventana.
- Guarda imágenes pequeñas DE TU PANTALLA en la carpeta
  screen-probe-pictures, dentro de la carpeta donde estás ahora. Pueden
  mostrar lo que tengas abierto, tu nombre y la foto de tu cuenta. Cierra
  antes lo que sea privado. Al final puedes borrarlas.
- Ctrl+C detiene la prueba en cualquier momento y quita el servicio.";
    press_enter_start: "Press Enter to start.", "Presiona Enter para empezar.";
    press_enter_next: "Press Enter when you are ready.", "Presiona Enter cuando quieras seguir.";
    skipped_no_enter:
"Nobody pressed Enter in 3 minutes: the test ends here.",
"Nadie presionó Enter en 3 minutos: la prueba termina aquí.";
    starting: "Starting the temporary service...", "Iniciando el servicio temporal...";

    step_normal:
"STEP 1 of 3: the normal desktop

A small window of this test opens at the top left. Do not touch the mouse
or the keyboard for about 20 seconds, until this terminal says so.",
"PASO 1 de 3: el escritorio normal

Se abre una ventana pequeña de esta prueba arriba a la izquierda. No
toques el mouse ni el teclado durante unos 20 segundos, hasta que esta
terminal lo diga.";
    step_uac:
"STEP 2 of 3: a UAC prompt (the one that asks for administrator rights)

1. Press Enter here.
2. Open the Start menu, type cmd and choose \"Run as administrator\".
3. When Windows asks, do NOT answer and do not touch anything. Within
   about 10 seconds the test presses Esc, which declines it, and the
   prompt closes by itself.
4. If it is still there after 20 seconds, choose \"No\" yourself.

Nothing gets opened or approved.",
"PASO 2 de 3: un aviso de UAC (el que pide permisos de administrador)

1. Presiona Enter aquí.
2. Abre el menú Inicio, escribe cmd y elige \"Ejecutar como administrador\".
3. Cuando Windows pregunte, NO respondas ni toques nada. En unos 10
   segundos la prueba presiona Esc, que lo rechaza, y el aviso se cierra
   solo.
4. Si sigue ahí después de 20 segundos, elige \"No\".

No se abre ni se aprueba nada.";
    uac_not_dimmed:
"Note: on this PC the UAC prompt does not use the secure desktop (or UAC
is off), so this step will probably find nothing. That is a valid result.",
"Nota: en esta PC el aviso de UAC no usa el escritorio seguro (o UAC está
desactivado), así que este paso quizás no encuentre nada. Es un resultado
válido.";
    step_lock:
"STEP 3 of 3: the lock screen

Read all of this first: while the PC is locked you cannot see it.

1. If this PC recognizes your face, cover the camera now.
2. Press Enter here, then press Win+L to lock the PC.
3. Do NOT touch anything for 40 seconds. You will see the test move the
   mouse, click once to lift the cover, type two harmless characters in
   the password or PIN field and delete them. It never presses Enter, so
   no sign-in is attempted.
4. After two beeps, or after 40 seconds if you hear none, sign in as
   always and come back here.",
"PASO 3 de 3: la pantalla de bloqueo

Lee todo esto antes: con la PC bloqueada no podrás verlo.

1. Si esta PC reconoce tu cara, tapa la cámara ahora.
2. Presiona Enter aquí y después Win+L para bloquear la PC.
3. NO toques nada durante 40 segundos. Verás que la prueba mueve el mouse,
   hace un clic para quitar la portada, escribe dos caracteres
   inofensivos en el campo de la contraseña o el PIN y los borra. Nunca
   presiona Enter, así que no se intenta iniciar sesión.
4. Después de dos pitidos, o de 40 segundos si no oyes nada, inicia sesión
   como siempre y vuelve aquí.";

    working: "Working, do not touch anything", "Trabajando, no toques nada";
    waiting_uac: "Waiting for the UAC prompt", "Esperando el aviso de UAC";
    waiting_lock: "Waiting for Win+L", "Esperando Win+L";
    seconds_left: "s left", "s restantes";
    step_done: "Step done. You can use the PC again.", "Paso terminado. Ya puedes usar la PC.";
    no_answer: "the helper did not answer in time", "el proceso auxiliar no respondió a tiempo";
    helper_not_started:
"The temporary service or its helper did not start",
"El servicio temporal o su proceso auxiliar no se inició";
    cancelled: "Stopped. Removing the temporary service...", "Prueba detenida. Quitando el servicio temporal...";
    cleaning: "Removing the temporary service...", "Quitando el servicio temporal...";
    cleaned: "Nothing of the test is left installed.", "No queda nada de la prueba instalado.";
    clean_failed:
"Something could not be removed. Run `screen_probe clean` in an
administrator terminal; if it fails too, restart the PC and repeat it.",
"Algo no se pudo quitar. Ejecuta `screen_probe clean` en una terminal de
administrador; si también falla, reinicia la PC y repítelo.";
    measuring:
"Measuring for about 30 seconds. A small window with moving bars opens;
nothing is clicked, typed or saved.",
"Midiendo durante unos 30 segundos. Se abre una ventana pequeña con barras
en movimiento; no se hace clic, ni se escribe, ni se guarda nada.";
    failed: "Did not work", "No funcionó";

    result_saved: "Saved in this folder as", "Guardado en esta carpeta como";
    result_not_saved: "The result file could not be written", "No se pudo escribir el archivo del resultado";
    pictures_there:
"The pictures of your screen are in screen-probe-pictures. Look at them now
if you want to check the answers. They are only on this PC.",
"Las imágenes de tu pantalla están en screen-probe-pictures. Míralas ahora
si quieres comprobar las respuestas. Solo están en esta PC.";
    pictures_question:
"Type D and press Enter to delete them, or just press Enter to keep them.",
"Escribe B y presiona Enter para borrarlas, o solo Enter para conservarlas.";
    pictures_deleted: "Pictures deleted.", "Imágenes borradas.";
    pictures_kept: "Pictures kept.", "Imágenes conservadas.";
    pictures_not_deleted:
"Some pictures could not be deleted: delete the folder by hand.",
"Algunas imágenes no se pudieron borrar: borra la carpeta a mano.";

    // ------------------------------------------------------ the result
    r_title: "Screen feasibility test: result", "Prueba de viabilidad de la pantalla: resultado";
    r_windows: "Windows", "Windows";
    r_gpu: "Graphics card", "Tarjeta gráfica";
    r_screen: "Screen", "Pantalla";
    r_run_as: "Ran as", "Se ejecutó como";
    r_system: "SYSTEM, started by a service", "SYSTEM, iniciado por un servicio";
    r_user: "the person's own account (`local`)", "la cuenta de la persona (`local`)";
    r_uac: "UAC on the secure desktop", "UAC en el escritorio seguro";
    r_question: "Question", "Pregunta";
    r_normal: "Normal desktop", "Escritorio normal";
    r_uac_column: "UAC prompt", "Aviso de UAC";
    r_lock: "Lock screen", "Pantalla de bloqueo";
    r_desktop: "Windows desktop name", "Nombre del escritorio de Windows";
    r_picture: "Real picture", "Imagen real";
    r_field_picture: "Real picture with the password or PIN field", "Imagen real con el campo de contraseña o PIN";
    r_mouse_moves: "Mouse moves", "El mouse se mueve";
    r_click: "Click arrives", "El clic llega";
    r_keyboard: "Keyboard arrives", "El teclado llega";
    r_field: "Password or PIN field takes keys", "El campo de contraseña o PIN acepta teclas";
    r_recover_in: "Capture back after switching to it", "Captura recuperada al entrar";
    r_recover_out: "Capture back after leaving it", "Captura recuperada al salir";
    r_notes: "Notes", "Notas";
    r_speed: "Speed on the normal desktop", "Velocidad en el escritorio normal";
    r_value: "Value", "Valor";
    r_fps: "Pictures captured per second", "Imágenes capturadas por segundo";
    r_copy: "Copy of a picture to memory, average", "Copia de una imagen a memoria, promedio";
    r_hw: "Hardware H.264 encoder", "Codificador H.264 por hardware";
    r_sw: "Windows' software encoder", "Codificador por software de Windows";
    r_low_latency: "accepts low latency", "acepta baja latencia";
    r_average: "average per picture", "promedio por imagen";
    r_worst: "worst", "peor";
    r_first: "first picture", "primera imagen";
    r_size: "average size", "tamaño promedio";
    r_others: "Other hardware encoders", "Otros codificadores por hardware";
    r_none: "none", "ninguno";
    r_method:
"Encoding: the whole captured picture scrolling, one picture at a time.",
"Codificación: toda la imagen capturada desplazándose, una imagen a la vez.";

    yes: "yes", "sí";
    no: "no", "no";
    unclear: "unclear", "no está claro";
    not_tested: "not tested", "sin probar";

    n_no_switch: "the secure desktop did not appear in time", "el escritorio seguro no apareció a tiempo";
    n_not_locked: "the PC was not locked in time", "la PC no se bloqueó a tiempo";
    n_closed_by_hand: "the prompt closed before Esc was sent", "el aviso se cerró antes de enviar Esc";
    n_wrong_state: "another secure screen appeared than the one expected", "apareció otra pantalla segura, no la esperada";
    n_unlocked_early: "the PC was unlocked before the test ended", "la PC se desbloqueó antes de terminar la prueba";
    n_not_unlocked: "still locked when the test stopped waiting", "seguía bloqueada cuando la prueba dejó de esperar";
    n_no_focus: "the test's window was covered or not active", "la ventana de la prueba estaba tapada o inactiva";
    n_cover_stayed: "neither the click nor the space bar changed the screen", "ni el clic ni la barra espaciadora cambiaron la pantalla";
    n_space_lifted: "the click did not lift the cover, the space bar did", "el clic no quitó la portada, la barra espaciadora sí";
    n_escape_reacted: "Esc did react: the lock screen takes keys, the field does not", "Esc sí reaccionó: la pantalla acepta teclas, el campo no";
    n_escape_ignored: "Esc did not react either", "Esc tampoco reaccionó";
    n_not_deleted: "the field changed but did not go back after deleting", "el campo cambió pero no volvió a su estado al borrar";
    n_picture_error: "capture error", "error de captura";
    n_input_refused: "Windows refused the input", "Windows rechazó la entrada";
    n_black: "black picture", "imagen negra";
    n_step_failed: "the step did not finish", "el paso no terminó";
    n_stopped: "stopped before the end", "se detuvo antes del final";
}

/// The sentence for a note code (`facts`); a code may carry a detail after
/// a colon, such as an error number.
pub fn note(t: &Texts, code: &str) -> String {
    let (code, detail) = code.split_once(':').unwrap_or((code, ""));
    let text = match code {
        "no_switch" => t.n_no_switch,
        "not_locked" => t.n_not_locked,
        "closed_by_hand" => t.n_closed_by_hand,
        "wrong_state" => t.n_wrong_state,
        "unlocked_early" => t.n_unlocked_early,
        "not_unlocked" => t.n_not_unlocked,
        "no_focus" => t.n_no_focus,
        "cover_stayed" => t.n_cover_stayed,
        "space_lifted" => t.n_space_lifted,
        "escape_reacted" => t.n_escape_reacted,
        "escape_ignored" => t.n_escape_ignored,
        "not_deleted" => t.n_not_deleted,
        "picture_error" => t.n_picture_error,
        "input_refused" => t.n_input_refused,
        "step_failed" => t.n_step_failed,
        "stopped" => t.n_stopped,
        other => other,
    };
    match detail {
        "" => text.to_string(),
        "black" => format!("{text} ({})", t.n_black),
        "no_answer" => format!("{text} ({})", t.no_answer),
        detail => format!("{text} ({detail})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_languages_have_every_text() {
        for (name, en, es) in ALL {
            assert!(!en.trim().is_empty() && !es.trim().is_empty(), "{name}");
            // The guided steps must have the same numbered points.
            let points = |s: &str| {
                s.lines()
                    .filter(|l| l.starts_with(|c: char| c.is_ascii_digit()))
                    .count()
            };
            assert_eq!(points(en), points(es), "{name}");
        }
    }

    #[test]
    fn fits_a_terminal() {
        for (name, en, es) in ALL {
            for line in en.lines().chain(es.lines()) {
                assert!(line.chars().count() <= 80, "{name}: {line}");
            }
        }
    }

    #[test]
    fn notes() {
        let t = Texts::new(Lang::En);
        assert_eq!(
            note(t, "picture_error:0x80070005"),
            "capture error (0x80070005)"
        );
        assert_eq!(
            note(Texts::new(Lang::Es), "stopped"),
            "se detuvo antes del final"
        );
    }
}
