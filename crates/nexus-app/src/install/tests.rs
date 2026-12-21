use super::*;
use crate::i18n::Texts;
use nexus_core::invite::InviteCode;

const FP: &str = "abababababababababababababababababababababababababababababababab";
const TOKEN: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

fn code() -> String {
    InviteCode::new("example.duckdns.org:8443", FP, TOKEN)
        .unwrap()
        .encode()
}

fn pc() -> Paths {
    paths(
        Some(Path::new("C:\\Program Files")),
        Some(Path::new("C:\\ProgramData")),
    )
    .unwrap()
}

#[test]
fn install_paths_come_from_program_files_and_program_data() {
    let p = pc();
    assert_eq!(p.dir, Path::new("C:\\Program Files").join("Arcadia Nexus"));
    assert_eq!(p.exe, p.dir.join("ArcadiaNexus.exe"));
    assert_eq!(p.wintun, p.dir.join("wintun.dll"));
    assert_eq!(p.old_exe, p.dir.join("ArcadiaNexus.exe.old"));
    assert_eq!(
        p.shortcut,
        Path::new("C:\\ProgramData")
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs")
            .join("Arcadia Nexus.lnk")
    );
    // The same data folder `join` and the service use.
    assert_eq!(
        p.data,
        crate::cli::default_data_dir(Some(Path::new("C:\\ProgramData")), None)
    );
    assert_eq!(
        p.data_parent,
        Path::new("C:\\ProgramData").join("Arcadia Nexus")
    );
    assert_eq!(paths(None, Some(Path::new("C:\\ProgramData"))), None);
    assert_eq!(paths(Some(Path::new("C:\\Program Files")), None), None);
}

#[test]
fn paths_compare_like_windows() {
    assert!(same_path(
        Path::new("C:\\Program Files\\Arcadia Nexus\\ArcadiaNexus.exe"),
        Path::new("\\\\?\\c:\\program files\\arcadia nexus\\ARCADIANEXUS.EXE")
    ));
    assert!(same_path(Path::new("C:/a/b/"), Path::new("c:\\A\\B")));
    assert!(!same_path(
        Path::new("C:\\Users\\a\\Downloads\\ArcadiaNexus.exe"),
        Path::new("C:\\Program Files\\Arcadia Nexus\\ArcadiaNexus.exe")
    ));
}

// --------------------------------------------------------------- first run

fn facts() -> LaunchFacts {
    LaunchFacts {
        no_args: true,
        ..LaunchFacts::default()
    }
}

#[test]
fn a_fresh_pc_opens_join() {
    assert_eq!(decide(&facts(), "0.1.0"), Launch::Join);
    // Even with a copy installed but no device (data deleted by hand).
    let f = LaunchFacts {
        installed: true,
        service_exists: true,
        ..facts()
    };
    assert_eq!(decide(&f, "0.1.0"), Launch::Join);
}

#[test]
fn arguments_and_the_installed_copy_open_the_normal_window() {
    let with_args = LaunchFacts {
        no_args: false,
        ..facts()
    };
    assert_eq!(decide(&with_args, "0.1.0"), Launch::Normal);
    let installed_copy = LaunchFacts {
        joined: true,
        installed: true,
        running_installed: true,
        service_exists: true,
        ..facts()
    };
    assert_eq!(decide(&installed_copy, "0.1.0"), Launch::Normal);
    // Not joined, but this is the installed copy: still the normal window
    // (no loop between the two windows).
    let unjoined_installed = LaunchFacts {
        joined: false,
        ..installed_copy
    };
    assert_eq!(decide(&unjoined_installed, "0.1.0"), Launch::Normal);
}

#[test]
fn a_deploy_folder_with_a_service_keeps_the_normal_window() {
    // Greg's own PC: joined, a service from the deploy folder, nothing in
    // Program Files.
    let f = LaunchFacts {
        joined: true,
        service_exists: true,
        ..facts()
    };
    assert_eq!(decide(&f, "0.1.0"), Launch::Normal);
    // Joined, no service, nothing installed: offer to install again.
    let f = LaunchFacts {
        joined: true,
        ..facts()
    };
    assert_eq!(decide(&f, "0.1.0"), Launch::Reinstall);
}

#[test]
fn the_downloaded_file_opens_the_installed_app_or_offers_an_update() {
    let f = |v: Option<&str>| LaunchFacts {
        joined: true,
        installed: true,
        service_exists: true,
        installed_version: v.map(String::from),
        ..facts()
    };
    assert_eq!(decide(&f(Some("0.1.0")), "0.1.0"), Launch::OpenInstalled);
    assert_eq!(decide(&f(Some("0.2.0")), "0.1.0"), Launch::OpenInstalled);
    assert_eq!(decide(&f(None), "0.2.0"), Launch::OpenInstalled);
    assert_eq!(decide(&f(Some("garbage")), "0.2.0"), Launch::OpenInstalled);
    assert_eq!(
        decide(&f(Some("0.1.0\r\n")), "0.2.0"),
        Launch::OfferUpdate {
            installed: "0.1.0".into()
        }
    );
}

#[test]
fn versions_compare_part_by_part() {
    use std::cmp::Ordering::*;
    assert_eq!(compare_versions("0.1.0", "0.1.0"), Some(Equal));
    assert_eq!(compare_versions("0.2.0", "0.1.9"), Some(Greater));
    assert_eq!(compare_versions("0.10.0", "0.9.0"), Some(Greater));
    assert_eq!(compare_versions("1.0", "1.0.0"), Some(Equal));
    assert_eq!(compare_versions("1.0.1", "1.0"), Some(Greater));
    assert_eq!(compare_versions("v1.2.3", "1.2.3"), Some(Equal));
    assert_eq!(compare_versions("0.2.0-beta.1", "0.2.0"), Some(Less));
    assert_eq!(compare_versions("0.2.0", "0.2.0-beta.1"), Some(Greater));
    assert_eq!(
        compare_versions("0.2.0-beta.2", "0.2.0-beta.1"),
        Some(Greater)
    );
    assert_eq!(compare_versions("0.2.0+build5", "0.2.0"), Some(Equal));
    assert_eq!(compare_versions("", "0.1.0"), None);
    assert_eq!(compare_versions("x.1", "0.1.0"), None);
    assert_eq!(
        compare_versions(nexus_core::version(), nexus_core::version()),
        Some(Equal)
    );
}

// ---------------------------------------------------------------- the form

#[test]
fn the_code_field_says_what_is_wrong() {
    let code = code();
    assert_eq!(code_state(""), CodeState::Empty);
    assert_eq!(code_state("  \n "), CodeState::Empty);
    assert_eq!(
        code_state(&code),
        CodeState::Valid {
            host: "example.duckdns.org".into()
        }
    );
    // As chat apps deliver it: quotes, line breaks.
    let wrapped = format!("\u{201c}{}\n{}\u{201d}", &code[..60], &code[60..]);
    assert!(matches!(code_state(&wrapped), CodeState::Valid { .. }));
    assert_eq!(
        code_state("hello"),
        CodeState::Invalid(CodeProblem::NotACode)
    );
    assert_eq!(
        code_state(&code.replace("nexus1:", "nexus2:")),
        CodeState::Invalid(CodeProblem::OtherVersion)
    );
    assert_eq!(
        code_state(&code[..code.len() - 10]),
        CodeState::Invalid(CodeProblem::CutOff)
    );
    assert_eq!(
        code_state(&format!("{code}AAAA")),
        CodeState::Invalid(CodeProblem::TooLong)
    );
    let last = code.chars().last().unwrap();
    let other = if last == 'A' { 'B' } else { 'A' };
    assert_eq!(
        code_state(&format!("{}{other}", &code[..code.len() - 1])),
        CodeState::Invalid(CodeProblem::Damaged)
    );
    // An IP coordinator shows its address.
    let ip = InviteCode::new("203.0.113.7:8443", FP, TOKEN)
        .unwrap()
        .encode();
    assert_eq!(
        code_state(&ip),
        CodeState::Valid {
            host: "203.0.113.7".into()
        }
    );
}

#[test]
fn every_problem_and_stage_has_a_text_in_both_languages() {
    for lang in [Lang::En, Lang::Es] {
        let t = Texts::new(lang);
        let keys = [
            CodeProblem::NotACode.key(),
            CodeProblem::OtherVersion.key(),
            CodeProblem::CutOff.key(),
            CodeProblem::TooLong.key(),
            CodeProblem::Damaged.key(),
        ]
        .into_iter()
        .chain(
            [
                Stage::Starting,
                Stage::Joining,
                Stage::Copying,
                Stage::Wintun,
                Stage::Service,
                Stage::Shortcut,
                Stage::Removing,
                Stage::Done,
            ]
            .map(Stage::key),
        );
        for key in keys {
            assert_ne!(t.t(key), key, "{key} missing");
        }
    }
}

#[test]
fn the_name_defaults_to_the_computer_name_and_follows_the_coordinator_rule() {
    assert_eq!(default_name(Some("DESKTOP-4F2K")), "DESKTOP-4F2K");
    assert_eq!(default_name(Some("  ")), "Device");
    assert_eq!(default_name(None), "Device");
    assert!(name_ok("PC de Pablo"));
    assert!(name_ok(&"ñ".repeat(64)));
    assert!(!name_ok(&"x".repeat(65)));
    assert!(!name_ok("   "));
    assert!(!name_ok("a\nb"));
}

// ---------------------------------------------------------------- handover

#[test]
fn handover_and_result_files_live_in_temp_with_fixed_names() {
    let temp = Path::new("C:\\Users\\pablo\\AppData\\Local\\Temp");
    let h = handover_path(temp, 4242, 0xdead_beef);
    assert_eq!(h, temp.join("ArcadiaNexus-join-4242-00000000deadbeef.toml"));
    let r = result_path(temp, 4242, 0xdead_beef);
    assert_eq!(
        r,
        temp.join("ArcadiaNexus-result-4242-00000000deadbeef.json")
    );
    assert!(is_handover_file(&h) && !is_result_file(&h));
    assert!(is_result_file(&r) && !is_handover_file(&r));
    for bad in [
        "C:\\Windows\\System32\\config\\SAM",
        "C:\\x\\ArcadiaNexus-join-.toml",
        "C:\\x\\ArcadiaNexus-join-1-zz.toml",
        "C:\\x\\ArcadiaNexus-join-1-ab.toml.exe",
        "C:\\x\\other-ArcadiaNexus-join-1-ab.toml",
    ] {
        assert!(!is_handover_file(Path::new(bad)), "{bad}");
        assert!(!is_result_file(Path::new(bad)), "{bad}");
    }
}

#[test]
fn the_handover_file_is_limited_like_device_toml() {
    let path = Path::new("C:\\Temp\\ArcadiaNexus-join-1-00.toml");
    assert_eq!(
        handover_acl_args(path, "PC\\pablo").join(" "),
        "C:\\Temp\\ArcadiaNexus-join-1-00.toml /inheritance:r /grant:r PC\\pablo:F \
         *S-1-5-32-544:F *S-1-5-18:F"
    );
}

#[test]
fn handover_round_trips_and_never_shows_the_code() {
    let h = Handover {
        code: code(),
        name: "PC de Pablo".into(),
    };
    let text = h.to_text();
    assert_eq!(Handover::parse(&text), Ok(h.clone()));
    assert!(!format!("{h:?}").contains(&code()[7..40]));
    let broken = text.replace("name", "nombre");
    let e = Handover::parse(&broken).unwrap_err();
    assert!(!e.contains(&code()[7..40]), "{e}");
    assert!(Handover::parse("code = \"  \"\nname = \"x\"").is_err());
}

#[test]
fn handover_and_result_files_are_created_and_removed() {
    let h = Handover {
        code: code(),
        name: "PC".into(),
    };
    let internal = exec::prepare_install(Some(&h), Lang::Es).unwrap();
    let Internal::Install {
        handover: Some(hp),
        result,
        lang,
    } = &internal
    else {
        panic!("not an install");
    };
    assert_eq!(*lang, Some(Lang::Es));
    assert!(is_handover_file(hp) && is_result_file(result));
    let text = std::fs::read_to_string(hp).unwrap();
    assert_eq!(Handover::parse(&text).unwrap(), h);
    assert_eq!(std::fs::read_to_string(result).unwrap(), "");
    assert_eq!(exec::read_progress(&internal), None);
    // The code is a file, never an argument.
    assert!(!internal.args().iter().any(|a| a.contains(&code()[7..40])));
    exec::finish(&internal);
    assert!(!hp.exists() && !result.exists(), "nothing is left behind");

    let update = exec::prepare_install(None, Lang::En).unwrap();
    assert!(matches!(update, Internal::Install { handover: None, .. }));
    exec::finish(&update);
    assert!(!update.result().exists());
}

// ------------------------------------------------------- internal commands

fn strings(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

#[test]
fn internal_commands_round_trip() {
    let temp = Path::new("C:\\Users\\pablo\\AppData\\Local\\Temp");
    let install = Internal::Install {
        handover: Some(handover_path(temp, 1, 2)),
        result: result_path(temp, 1, 2),
        lang: Some(Lang::Es),
    };
    assert_eq!(parse_internal(&install.args()), Some(Ok(install.clone())));
    let update = Internal::Install {
        handover: None,
        result: result_path(temp, 1, 2),
        lang: None,
    };
    assert_eq!(parse_internal(&update.args()), Some(Ok(update)));
    let uninstall = Internal::Uninstall {
        delete_data: true,
        result: result_path(temp, 1, 3),
        lang: Some(Lang::En),
    };
    assert_eq!(
        uninstall.args()[..2],
        [
            "uninstall-elevated".to_string(),
            "--delete-data".to_string()
        ]
    );
    assert_eq!(parse_internal(&uninstall.args()), Some(Ok(uninstall)));
    // Other command lines are not ours.
    assert_eq!(parse_internal(&[]), None);
    assert_eq!(parse_internal(&strings(&["join", "--code", "x"])), None);
}

#[test]
fn malformed_internal_commands_are_refused() {
    let r = "C:\\T\\ArcadiaNexus-result-1-02.json";
    let h = "C:\\T\\ArcadiaNexus-join-1-02.toml";
    for args in [
        vec!["install-elevated"],
        vec!["install-elevated", "--result"],
        vec!["install-elevated", "--result", "C:\\Windows\\win.ini"],
        vec![
            "install-elevated",
            "--result",
            r,
            "--handover",
            "C:\\x.toml",
        ],
        vec!["install-elevated", "--result", r, "--delete-data"],
        vec!["install-elevated", "--result", r, "--lang", "fr"],
        vec!["install-elevated", "--result", r, "--code", "nexus1:x"],
        vec!["uninstall-elevated", "--result", r, "--handover", h],
    ] {
        assert_eq!(parse_internal(&strings(&args)), Some(Err(())), "{args:?}");
    }
}

#[test]
fn arguments_are_quoted_for_windows() {
    assert_eq!(quote_arg("plain"), "plain");
    assert_eq!(quote_arg(""), "\"\"");
    assert_eq!(
        quote_arg("C:\\Users\\Ana María\\Temp\\f.json"),
        "\"C:\\Users\\Ana María\\Temp\\f.json\""
    );
    assert_eq!(
        quote_arg("C:\\dir with space\\"),
        "\"C:\\dir with space\\\\\""
    );
    assert_eq!(quote_arg("say \"hi\""), "\"say \\\"hi\\\"\"");
    assert_eq!(quote_arg("a\\\"b"), "\"a\\\\\\\"b\"");
    assert_eq!(
        command_line(&strings(&[
            "install-elevated",
            "--result",
            "C:\\a b\\r.json"
        ])),
        "install-elevated --result \"C:\\a b\\r.json\""
    );
}

// -------------------------------------------------------------- the plans

fn install_facts() -> InstallFacts {
    InstallFacts {
        paths: pc(),
        source_exe: PathBuf::from("C:\\Users\\pablo\\Downloads\\ArcadiaNexus.exe"),
        with_code: true,
        joined: false,
        service: ServiceState::Missing,
        wintun: WintunSource::Embedded,
    }
}

#[test]
fn a_fresh_install_joins_first_then_installs() {
    let p = pc();
    let steps = install_plan(&install_facts()).unwrap();
    assert_eq!(
        steps,
        vec![
            Step::Join,
            Step::CopyExe {
                from: PathBuf::from("C:\\Users\\pablo\\Downloads\\ArcadiaNexus.exe"),
                to: p.exe.clone()
            },
            Step::ExtractWintun {
                to: p.wintun.clone()
            },
            Step::InstallService { exe: p.exe.clone() },
            Step::StartService { exe: p.exe.clone() },
            Step::Shortcut {
                link: p.shortcut.clone(),
                target: p.exe.clone()
            },
        ]
    );
    assert_eq!(
        steps.iter().map(Step::stage).collect::<Vec<_>>(),
        [
            Stage::Joining,
            Stage::Copying,
            Stage::Wintun,
            Stage::Service,
            Stage::Service,
            Stage::Shortcut
        ]
    );
}

#[test]
fn without_an_embedded_dll_a_file_next_to_the_exe_is_copied() {
    let dll = PathBuf::from("C:\\Users\\pablo\\Downloads\\wintun.dll");
    let f = InstallFacts {
        wintun: WintunSource::File(dll.clone()),
        ..install_facts()
    };
    let steps = install_plan(&f).unwrap();
    assert!(steps.contains(&Step::CopyWintun {
        from: dll,
        to: pc().wintun
    }));
    assert!(!steps
        .iter()
        .any(|s| matches!(s, Step::ExtractWintun { .. })));
}

#[test]
fn no_dll_anywhere_stops_before_the_code_is_spent() {
    let f = InstallFacts {
        wintun: WintunSource::Missing,
        ..install_facts()
    };
    assert_eq!(install_plan(&f), Err(PlanError::NoWintun));
    assert_eq!(wintun_source(false, None, false), WintunSource::Missing);
    assert_eq!(wintun_source(true, None, false), WintunSource::Embedded);
    assert_eq!(
        wintun_source(false, Some(PathBuf::from("w.dll")), true),
        WintunSource::File(PathBuf::from("w.dll"))
    );
    assert_eq!(wintun_source(false, None, true), WintunSource::Installed);
}

#[test]
fn an_update_stops_the_service_and_does_not_join_again() {
    let f = InstallFacts {
        with_code: false,
        joined: true,
        service: ServiceState::Running,
        ..install_facts()
    };
    let steps = install_plan(&f).unwrap();
    assert_eq!(steps[0], Step::StopService);
    assert!(!steps.contains(&Step::Join));
    // An older version's service gets the firewall rule before it starts
    // (`service install` adds it for a new one).
    let at = |s: &Step| steps.iter().position(|x| x == s);
    let rule = at(&Step::AllowFiles { exe: pc().exe }).expect("the rule");
    assert!(Some(rule) < at(&Step::StartService { exe: pc().exe }));
    let new = install_plan(&install_facts()).unwrap();
    assert!(!new.iter().any(|s| matches!(s, Step::AllowFiles { .. })));
    assert!(!steps
        .iter()
        .any(|s| matches!(s, Step::InstallService { .. })));
    assert!(steps.contains(&Step::StartService { exe: pc().exe }));
}

#[test]
fn a_retry_after_joining_continues_where_it_stopped() {
    // The join worked, the copy failed: "Try again" has the code again but
    // the device exists, so it is not joined twice.
    let f = InstallFacts {
        joined: true,
        service: ServiceState::Stopped,
        wintun: WintunSource::Installed,
        ..install_facts()
    };
    let steps = install_plan(&f).unwrap();
    assert!(!steps.contains(&Step::Join));
    assert!(!steps.iter().any(|s| matches!(
        s,
        Step::ExtractWintun { .. } | Step::CopyWintun { .. } | Step::InstallService { .. }
    )));
    assert!(steps.contains(&Step::StartService { exe: pc().exe }));
}

#[test]
fn the_installed_copy_is_not_copied_onto_itself() {
    let f = InstallFacts {
        source_exe: PathBuf::from("c:\\program files\\arcadia nexus\\arcadianexus.exe"),
        joined: true,
        with_code: false,
        ..install_facts()
    };
    let steps = install_plan(&f).unwrap();
    assert!(!steps.iter().any(|s| matches!(s, Step::CopyExe { .. })));
    let f = InstallFacts {
        joined: false,
        with_code: false,
        ..install_facts()
    };
    assert_eq!(install_plan(&f), Err(PlanError::NoCode));
}

fn uninstall_facts(delete_data: bool) -> UninstallFacts {
    UninstallFacts {
        paths: pc(),
        running_exe: pc().exe,
        service: ServiceState::Running,
        delete_data,
    }
}

#[test]
fn uninstall_keeps_the_data_unless_asked() {
    let p = pc();
    let steps = uninstall_plan(&uninstall_facts(false));
    assert_eq!(
        steps,
        vec![
            UninstallStep::RemoveService,
            UninstallStep::DeleteFile(p.shortcut.clone()),
            UninstallStep::DeleteFile(p.wintun.clone()),
            UninstallStep::DeleteFile(p.old_exe.clone()),
            UninstallStep::DeleteRunningExe {
                exe: p.exe.clone(),
                dir: p.dir.clone()
            },
        ]
    );
    let steps = uninstall_plan(&uninstall_facts(true));
    assert!(steps.contains(&UninstallStep::DeleteData {
        data: p.data.clone(),
        parent: p.data_parent.clone()
    }));
    // The running exe is always the last thing.
    assert!(matches!(
        steps.last(),
        Some(UninstallStep::DeleteRunningExe { .. })
    ));
}

#[test]
fn uninstall_from_elsewhere_deletes_the_folder_at_once() {
    let p = pc();
    let f = UninstallFacts {
        running_exe: PathBuf::from("D:\\Development\\Arcadia Nexus\\ArcadiaNexus.exe"),
        service: ServiceState::Missing,
        ..uninstall_facts(false)
    };
    let steps = uninstall_plan(&f);
    assert!(!steps.contains(&UninstallStep::RemoveService));
    assert_eq!(
        steps[steps.len() - 2..],
        [
            UninstallStep::DeleteFile(p.exe.clone()),
            UninstallStep::DeleteDir(p.dir.clone())
        ]
    );
}

#[test]
fn uninstall_is_offered_only_in_the_installed_copy() {
    let p = pc();
    assert!(uninstall_offered(Some(&p.exe), Some(&p.exe)));
    assert!(!uninstall_offered(
        Some(Path::new(
            "D:\\Development\\Arcadia Nexus\\ArcadiaNexus.exe"
        )),
        Some(&p.exe)
    ));
    assert!(!uninstall_offered(None, Some(&p.exe)));
    assert!(!uninstall_offered(Some(&p.exe), None));
}

#[test]
fn only_own_folders_are_deleted_recursively() {
    let p = pc();
    assert!(is_own_dir(&p.dir));
    assert!(is_own_dir(&p.data));
    assert!(is_own_dir(&p.data_parent));
    for other in [
        "C:\\",
        "C:\\Program Files",
        "C:\\ProgramData",
        "C:\\Windows\\Agent",
    ] {
        assert!(!is_own_dir(Path::new(other)), "{other}");
    }
}

#[test]
fn helper_scripts_take_paths_from_variables() {
    let root = Path::new("C:\\Windows");
    let p = pc();
    let s = shortcut_command(root, &p.shortcut, &p.exe);
    assert_eq!(
        s.program,
        Path::new("C:\\Windows")
            .join("System32")
            .join("WindowsPowerShell")
            .join("v1.0")
            .join("powershell.exe")
    );
    let script = s.args.last().unwrap();
    assert!(script.contains("$env:NEXUS_LNK") && !script.contains("Program Files"));
    assert!(s
        .env
        .contains(&("NEXUS_TARGET".to_string(), p.exe.display().to_string())));
    let cleanup = cleanup_command(root, &p.exe, &p.dir);
    let script = cleanup.args.last().unwrap();
    assert!(script.contains("-LiteralPath $f") && script.contains("-lt 120"));
    assert!(!script.contains("Arcadia Nexus"));
    assert_eq!(
        cleanup.env,
        vec![
            (
                "NEXUS_CLEANUP_FILE".to_string(),
                p.exe.display().to_string()
            ),
            ("NEXUS_CLEANUP_DIR".to_string(), p.dir.display().to_string()),
        ]
    );
}

// --------------------------------------------------------- the outcome

#[test]
fn coordinator_answers_become_failure_kinds() {
    let refused = |code| CoordError::Refused { status: 403, code };
    assert_eq!(
        coord_fail_kind(&refused(ErrorCode::InviteUsed)),
        FailKind::InviteUsed
    );
    assert_eq!(
        coord_fail_kind(&refused(ErrorCode::InviteExpired)),
        FailKind::InviteExpired
    );
    assert_eq!(
        coord_fail_kind(&refused(ErrorCode::InviteRevoked)),
        FailKind::InviteRevoked
    );
    assert_eq!(
        coord_fail_kind(&refused(ErrorCode::InviteUnknown)),
        FailKind::InviteUnknown
    );
    assert_eq!(
        coord_fail_kind(&refused(ErrorCode::InvalidName)),
        FailKind::NameRefused
    );
    assert_eq!(
        coord_fail_kind(&CoordError::Connect {
            address: "example.duckdns.org:8443".into(),
            error: "refused".into()
        }),
        FailKind::Unreachable
    );
    assert_eq!(
        coord_fail_kind(&CoordError::Resolve {
            host: "example.duckdns.org".into(),
            error: "no such host".into()
        }),
        FailKind::Unreachable
    );
    assert_eq!(
        coord_fail_kind(&CoordError::WrongCertificate),
        FailKind::WrongCertificate
    );
    assert_eq!(
        coord_fail_kind(&CoordError::BadResponse("x".into())),
        FailKind::Other
    );
    assert!(FailKind::Unreachable.retry_helps() && FailKind::Uac.retry_helps());
    assert!(!FailKind::InviteExpired.retry_helps());
}

#[test]
fn progress_round_trips_and_gives_the_outcome() {
    let p = Progress {
        stage: Stage::Joining,
        failure: Some(Failure {
            kind: FailKind::InviteExpired,
            detail: "expired".into(),
        }),
    };
    let json = p.to_json();
    assert!(json.contains("\"joining\"") && json.contains("\"invite_expired\""));
    assert_eq!(Progress::parse(&json), Some(p.clone()));
    assert_eq!(Progress::parse(""), None, "the empty file before the start");

    assert_eq!(outcome(&Elevated::Exited(0), None), Ok(()));
    assert_eq!(
        outcome(&Elevated::Exited(1), Some(&p)),
        Err(p.failure.clone().unwrap())
    );
    assert_eq!(
        outcome(&Elevated::Refused, None).unwrap_err().kind,
        FailKind::Uac
    );
    let unknown = outcome(&Elevated::Exited(3), None).unwrap_err();
    assert_eq!(unknown.kind, FailKind::Other);
    assert!(unknown.detail.contains('3'));
    assert_eq!(
        outcome(&Elevated::NotStarted("no".into()), None)
            .unwrap_err()
            .detail,
        "no"
    );
}

// ---------------------------------------------------------- wintun.dll

#[test]
fn sha256_is_lowercase_hex() {
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn pe_machine_reads_the_coff_header() {
    let mut pe = vec![0u8; 0x100];
    pe[..2].copy_from_slice(b"MZ");
    pe[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
    pe[0x80..0x84].copy_from_slice(b"PE\0\0");
    pe[0x84..0x86].copy_from_slice(&MACHINE_AMD64.to_le_bytes());
    assert_eq!(pe_machine(&pe), Some(MACHINE_AMD64));
    pe[0x84..0x86].copy_from_slice(&0x014cu16.to_le_bytes()); // i386
    assert_eq!(pe_machine(&pe), Some(0x014c));
    assert_eq!(pe_machine(b"MZ"), None);
    assert_eq!(pe_machine(b"not a dll at all, just text"), None);
    pe[0x3c..0x40].copy_from_slice(&0xffff_fff0u32.to_le_bytes());
    assert_eq!(pe_machine(&pe), None, "offset past the end");
}

#[test]
fn an_embedded_dll_matches_its_recorded_hash() {
    // Without NEXUS_WINTUN_DLL at build time there is none (tests, CI).
    if let Some(dll) = WINTUN {
        assert_eq!(sha256_hex(dll.bytes), dll.sha256);
        assert_eq!(pe_machine(dll.bytes), Some(MACHINE_AMD64));
    }
}
