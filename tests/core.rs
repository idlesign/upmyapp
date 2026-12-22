use std::collections::BTreeMap;
use std::fs;
use std::process::Command;

use anyhow::Result;
use upmyapp::api::Request;
use upmyapp::manifest::{Manifest, render};
use upmyapp::source::{Index, Source, Target};
use upmyapp::state::{Origin, State};
use upmyapp::system::Layout;
use upmyapp::Reason;

#[test]
fn distinguishes_registered_names_from_explicit_sources() -> Result<()> {
    assert_eq!("sanea".parse::<Target>()?, Target::Registered("sanea".into()));
    assert_eq!("pypi:SaneCMP_sanea==1.0rc1".parse::<Target>()?,
        Target::PyPi { package: "sanecmp-sanea".into(), version: Some("1.0rc1".parse()?), index: Index::default() });
    assert_eq!("./app.whl".parse::<Target>()?, Target::Local("./app.whl".into()));
    let Target::GitHub(mut github) = "gh:Org/App@feat/example".parse()? else {
        anyhow::bail!("Expected a GitHub source");
    };
    github.add_dependency("gh:org/library")?;
    assert!(github.add_dependency("gh:org/app").is_err());
    assert!(github.add_dependency("gh:org/library@another").is_err());
    assert!(github.add_dependency("pypi:library").is_err());
    for invalid in ["gh:repo", "gh:/repo", "gh:org/repo@", "gh:org/repo@../test", "gh:org/repo@-option",
        "gh:org/repo@a?b", "gh:org/repo@a#b", "gh:org/repo@ref with space", "gh:https://example.org/repo",
        "../sanea", "pypi:--index", "pypi:name==1/2", "https://example.org", "uma"] {
        assert!(invalid.parse::<Target>().is_err(), "{invalid}");
    }
    Ok(())
}

#[test]
fn expands_actions_and_generates_service_without_shell_interpolation() -> Result<()> {
    let manifest = Manifest::parse(br#"
name: reports
bootstrap: true
update:
  check: validate
components:
  worker:
    cmd: [reports, worker, "100% $HOME"]
"#)?;
    let layout = Layout::build(&manifest, &BTreeMap::new())?;
    let service = std::str::from_utf8(&layout.files["/etc/systemd/system/reports-worker.service"])?;

    assert_eq!(manifest.bootstrap.unwrap().expand("reports", "bootstrap")?, ["reports", "bootstrap"]);
    assert_eq!(manifest.update.check.unwrap().expand("reports", "check")?, ["reports", "validate"]);
    assert!(service.contains(r#"ExecStart=/opt/reports/bin/reports "worker" "100%% $$HOME""#));
    assert!(service.contains("User=reports\n"));
    assert!(service.contains("Environment=UMA_SOCKET=/run/uma/reports.sock"));
    assert!(service.find("generated/.env") < service.find(".env.local"));
    Ok(())
}

#[test]
fn expands_update_hooks_without_rewriting_explicit_commands() -> Result<()> {
    let hooks = Manifest::parse(br#"
name: reports
components: {reports: {cmd: serve}}
update: {check: true, before: true, after: true}
"#)?.update;
    assert_eq!(hooks.check.unwrap().expand("reports", "check")?, ["reports", "check"]);
    assert_eq!(hooks.before.unwrap().expand("reports", "before")?, ["reports", "update-before"]);
    assert_eq!(hooks.after.unwrap().expand("reports", "after")?, ["reports", "update-after"]);

    let manifest = Manifest::parse(br#"
name: ledger
components: {ledger: {cmd: serve}}
update: {before: [ledger, before, --quiet], after: prepare}
"#)?;
    assert_eq!(manifest.update.before.unwrap().expand("ledger", "before")?, ["ledger", "before", "--quiet"]);
    assert_eq!(manifest.update.after.unwrap().expand("ledger", "after")?, ["ledger", "prepare"]);
    Ok(())
}

#[test]
fn applies_service_restrictions_in_both_readiness_modes() -> Result<()> {
    let manifest = Manifest::parse(br#"
name: reports
components:
  reports: {cmd: serve}
  worker: {cmd: run, exec: false}
  importer: {cmd: run, exec: true}
"#)?;
    let layout = Layout::build(&manifest, &BTreeMap::new())?;

    for (name, expected) in [("reports", "notify"), ("reports-worker", "notify"), ("reports-importer", "exec")] {
        let unit = std::str::from_utf8(&layout.files[&format!("/etc/systemd/system/{name}.service")])?;
        assert!(unit.contains(&format!("\nType={expected}\n")), "{name}");
        for directive in [
            "PrivateDevices=yes", "ProtectControlGroups=yes", "ProtectKernelLogs=yes",
            "ProtectKernelModules=yes", "ProtectKernelTunables=yes", "RestrictNamespaces=yes",
            "RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6", "RestrictRealtime=yes",
            "LockPersonality=yes", "SystemCallArchitectures=native",
        ] {
            assert!(unit.lines().any(|line| line == directive), "{name}: missing {directive}");
        }
    }
    Ok(())
}

#[test]
fn associates_related_units_and_rejects_resource_escape() -> Result<()> {
    let manifest = Manifest::parse(b"name: sanex\ncomponents:\n  sanex: {}\n")?;
    let mut files = BTreeMap::from([
        ("services/sanex.service".into(), b"[Service]\nExecStart={{ bin_dir }}/sanex service".to_vec()),
        ("services/sanex.path".into(), b"[Path]\nPathExists=/opt/sanex/config".to_vec()),
        ("icons/sample.png".into(), vec![137, 80, 78, 71]),
    ]);
    let layout = Layout::build(&manifest, &files)?;
    assert_eq!(layout.units, ["sanex.service", "sanex.path"]);
    let service = std::str::from_utf8(&layout.files["/etc/systemd/system/sanex.service"])?;
    assert!(service.contains("ExecStart=/opt/sanex/bin/sanex service"));
    assert!(!service.contains("Type="));
    assert!(!service.contains("PrivateDevices="));
    assert!(!service.contains("RestrictAddressFamilies="));
    assert!(layout.files.contains_key("/usr/share/icons/sample.png"));

    files.insert("icons/../../etc/other".into(), Vec::new());
    assert!(Layout::build(&manifest, &files).err().unwrap().to_string().contains("Unsafe"));
    Ok(())
}

#[test]
fn rejects_unsafe_or_ambiguous_manifests_before_installing() {
    for yaml in [
        "name: app\nname: other\ncomponents: {worker: {}}",
        "name: app\ncomponents: {worker: {cmd: run, typo: true}}",
        "name: root\ncomponents: {worker: {}}",
        "name: app\ncomponents: {}",
        "name: app\ncomponents: {worker: {cmd: [../tool]}}",
        "name: app\ncomponents: {worker: {cmd: true}}",
        "name: app\ncomponents: {worker: {cmd: run, service: other}}",
        "name: app\ncomponents: {worker: {exec: true}}",
        "name: app\ncomponents: {worker: {cmd: run, exec: 1}}",
        "name: app\ncomponents: {worker: {cmd: run}}\nadmin: true",
        "name: app\ncomponents: {worker: {}}\ngenerate: {tls: {type: certificate, hosts: [bad/name]}}",
    ] {
        assert!(Manifest::parse(yaml.as_bytes()).is_err(), "{yaml}");
    }
}

#[test]
fn checks_minimum_uma_before_new_manifest_fields() -> Result<()> {
    let parse = |extra: &str| Manifest::parse(format!(
        "name: myapp\ncomponents: {{myapp: {{cmd: serve}}}}\n{extra}"
    ).as_bytes());
    let current = env!("CARGO_PKG_VERSION");
    for version in ["0.0.1", current, upmyapp::VERSION] {
        let manifest = parse(&format!("uma_required: \"{version}\""))?;
        assert_eq!(manifest.uma_required.as_deref(), Some(version));
    }
    for invalid in ["null", "true", "1.2", "'>=0.1.0'"] {
        let error = parse(&format!("uma_required: {invalid}")).unwrap_err();
        assert!(error.to_string().contains("Invalid uma_required"));
    }
    let error = parse("future_setting: true\numa_required: '999.0.0'").unwrap_err();
    assert_eq!(Reason::from_error(&error), Reason::UmaVersionMismatch);
    assert!(error.to_string().contains(&format!("myapp requires UMA 999.0.0 or later. Installed: {current}")));
    assert!(error.to_string().contains("uma self-update"));
    Ok(())
}

#[test]
fn validates_a_local_manifest_from_an_unrelated_directory() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("uma.yml");
    let validate = |target: &str| Command::new(env!("CARGO_BIN_EXE_uma"))
        .current_dir(directory.path()).args(["validate", target]).output();
    let manifest = "name: myapp\ncomponents: {myapp: {cmd: serve}}\numa_required: '0.0.1'\n";
    fs::write(&path, manifest)?;
    assert!(validate("./uma.yml")?.status.success());

    fs::write(&path, format!("{manifest}future_setting: true\n"))?;
    let invalid = validate("./uma.yml")?;
    assert!(!invalid.status.success());
    assert!(invalid.stdout.is_empty());
    assert!(String::from_utf8(invalid.stderr)?.contains("Invalid uma.yml"));
    let remote = validate("pypi:myapp")?;
    assert!(!remote.status.success());
    assert!(String::from_utf8(remote.stderr)?.contains("Expected a local manifest"));
    Ok(())
}

#[test]
fn does_not_expand_secrets_recursively() -> Result<()> {
    let context = BTreeMap::from([("key".into(), "{{ nested }}".into())]);
    assert_eq!(render("value={{ key }}", &context)?, "value={{ nested }}");
    assert!(render("{{ missing }}", &context).is_err());
    Ok(())
}

#[test]
fn malformed_check_cannot_trigger_update() -> Result<()> {
    assert_eq!(Request::parse(br#"{"action":"diag"}"#)?, Request::Diag);
    assert_eq!(Request::parse(br#"{"action":"update"}"#)?, Request::Update { check_only: false, version: None });
    assert_eq!(Request::parse(br#"{"action":"update","params":{"check_only":true}}"#)?,
        Request::Update { check_only: true, version: None });
    assert_eq!(Request::parse(br#"{"action":"update","params":{"version":"1.0rc1"}}"#)?,
        Request::Update { check_only: false, version: Some("1.0rc1".parse()?) });
    assert_eq!(Request::parse(br#"{"action":"update","params":{"check_only":true,"version":"2"}}"#)?,
        Request::Update { check_only: true, version: Some("2".parse()?) });
    for input in [
        r#"["update"]"#,
        r#"{"action":"update","params":[]}"#,
        r#"{"action":"update","params":{"check_only":true,"check_only":false}}"#,
        r#"{"action":"update","params":{"check_only":null}}"#,
        r#"{"action":"update","params":{"check_only":"true"}}"#,
        r#"{"action":"update","params":{"check":true}}"#,
        r#"{"action":"update","check_only":true}"#,
        r#"{"action":"update","params":{"version":null}}"#,
        r#"{"action":"update","params":{"version":1}}"#,
        r#"{"action":"update","params":{"version":">=1"}}"#,
        r#"{"action":"update","params":{"version":"1","version":"2"}}"#,
        r#"{"action":"update","params":{"version":"gh:org/repo"}}"#,
        r#"{"action":"update","params":{"version":"../1"}}"#,
        r#"{"action":"update","params":{"with":"gh:org/lib"}}"#,
        r#"{"action":"diag","params":{"version":"1"}}"#,
        r#"{"action":"diag","app":"other"}"#,
    ] {
        assert!(Request::parse(input.as_bytes()).is_err(), "{input}");
    }
    Ok(())
}

#[test]
fn keeps_ten_operations_per_action_and_blocks_unconfirmed_recovery() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let mut state = State::default();
    let install = state.begin(Origin::Cli, "install", None)?;
    state.finish(None)?;
    for version in 1..=11 {
        state.begin(Origin::Cli, "update", Some(version.to_string().parse()?))?;
        state.finish(None)?;
    }
    let mut checks = Vec::new();
    for _ in 0..12 {
        checks.push(state.begin(Origin::Api, "update_check", None)?);
        state.finish(None)?;
    }
    let id = state.begin(Origin::Api, "update", None)?;
    assert_eq!(state.operations[0].result.error, None);
    assert_eq!(state.operations[0].result.msg, None);
    let busy = state.begin(Origin::Api, "update", None).unwrap_err();
    assert_eq!(Reason::from_error(&busy), Reason::OperationInProgress);
    state.recovery_required = true;
    state.finish(Some((Reason::OperationInterrupted, "Interrupted")))?;
    state.save(directory.path())?;

    let mut loaded = State::load(directory.path())?;
    assert_eq!(loaded.operations.len(), 21);
    assert_eq!(loaded.operations[0].id, id);
    assert_eq!(loaded.operations[0].origin, Origin::Api);
    assert_eq!(loaded.operations[0].result.error, Some(Reason::OperationInterrupted));
    let failure = serde_json::to_value(&loaded.operations[0])?;
    assert_eq!(failure["status"], "failed");
    assert_eq!(failure["stage"], "pkg_download");
    assert!(failure["started_at"].as_str().is_some_and(|time| time.ends_with('Z')));
    assert_eq!(failure["result"], serde_json::json!({
        "version_new": null, "error": "operation_interrupted", "msg": "Interrupted"
    }));
    assert_eq!(loaded.operations[1].status, "success");
    assert_eq!(loaded.operations[1].result.error, None);
    assert_eq!(loaded.operations[1].result.msg, None);
    let saved_checks: Vec<_> = loaded.operations.iter().filter(|item| item.action == "update_check")
        .map(|item| item.id).collect();
    assert_eq!(saved_checks, checks.into_iter().rev().take(10).collect::<Vec<_>>());
    assert_eq!(loaded.operations[19].result.version_new, Some("3".parse()?));
    assert_eq!(loaded.operations[20].id, install);
    let blocked = loaded.begin(Origin::Api, "update", None).unwrap_err();
    assert_eq!(Reason::from_error(&blocked), Reason::OperationRecoveryRequired);
    assert_eq!(serde_json::to_value(Reason::from_error(&blocked))?, "operation_recovery_required");
    Ok(())
}

#[test]
fn distinguishes_unchanged_versions_and_cancellation_from_failure() -> Result<()> {
    let mut state = State { version: Some("1.9".parse()?), ..State::default() };
    state.begin(Origin::Cli, "update", Some("1.9.0".parse()?))?;
    state.finish(None)?;
    assert_eq!(state.operations[0].status, "success");
    assert_eq!(state.operations[0].result.version_new, None);

    state.begin(Origin::Cli, "update", Some("1.10".parse()?))?;
    state.finish(Some((Reason::OperationCancelled, "Cancelled")))?;
    let cancelled = serde_json::to_value(&state.operations[0])?;
    assert_eq!(cancelled["status"], "cancelled");
    assert_eq!(cancelled["stage"], "pkg_validate");
    assert_eq!(cancelled["result"], serde_json::json!({"version_new":"1.10","error":null,"msg":null}));
    Ok(())
}

#[test]
fn shows_help_from_unrelated_directory_and_rejects_unknown_commands() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let run = |arg: &str| Command::new(env!("CARGO_BIN_EXE_uma"))
        .current_dir(directory.path()).arg(arg).output();
    let help = run("--help")?;
    let error = run("unknown")?;
    assert!(help.status.success());
    let usage = String::from_utf8(help.stdout)?;
    assert!(usage.contains("uma up"));
    for action in ["stop", "start", "restart"] {
        assert!(usage.contains(&format!("uma {action} <application>")));
        let invalid = Command::new(env!("CARGO_BIN_EXE_uma"))
            .current_dir(directory.path()).args([action, "other.service"]).output()?;
        assert!(!invalid.status.success());
        assert!(String::from_utf8(invalid.stderr)?.contains("Invalid or reserved name"));
    }
    assert!(!error.status.success());
    assert!(error.stdout.is_empty());
    assert!(!error.stderr.is_empty());
    Ok(())
}

#[test]
fn rejects_invalid_installation_arguments_before_requesting_privileges() -> Result<()> {
    let directory = tempfile::tempdir()?;
    for (arguments, message) in [
        (vec!["pypi:reports", "--with", "gh:org/lib"], "--with requires a gh: installation"),
        (vec!["gh:org/app", "--with", "other.whl"], "Expected gh:"),
        (vec!["gh:org/app", "--with", "gh:org/app"], "Duplicate GitHub repository"),
        (vec!["reports", "--restore-state", "/backup"], "new installation"),
        (vec!["pypi:reports", "--restore-env"], "Missing path"),
        (vec!["reports.whl", "--restore-state", "relative"], "absolute path"),
        (vec!["reports.whl", "--restore-env", "/first", "--restore-env", "/second"], "Duplicate option"),
        (vec!["reports", "--restore", "/backup"], "new installation"),
        (vec!["reports", "--restore-generated", "/backup"], "new installation"),
        (vec!["reports.whl", "--restore", "relative"], "absolute path"),
        (vec!["reports.whl", "--restore-generated"], "Missing path"),
        (vec!["reports.whl", "--restore-generated", "/a", "--restore-generated", "/b"], "Duplicate option"),
        (vec!["reports.whl", "--restore", "/backup", "--restore-env", "/env"], "cannot be combined"),
        (vec!["reports.whl", "--restore-state", "/state", "--restore", "/backup"], "cannot be combined"),
        (vec!["reports.whl", "--restore-other", "/backup"], "Usage:"),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_uma"))
            .current_dir(directory.path()).arg("up").args(arguments).output()?;
        assert!(!output.status.success());
        assert!(String::from_utf8(output.stderr)?.contains(message));
    }
    Ok(())
}

#[test]
fn rejects_downgrades_from_local_wheels_and_pypi() -> Result<()> {
    let state = State {
        version: Some("2.0".parse()?),
        distribution: "example".into(),
        source: Source::PyPi { index: Index::default() },
        ..State::default()
    };

    for source in [&Source::Local, &state.source] {
        let error = state.needs_installation("example", source, &"2.0rc1".parse()?).unwrap_err();
        assert_eq!(error.to_string(), "Downgrade refused");
    }
    assert!(!state.needs_installation("example", &state.source, &"2.0.0".parse()?)?);
    assert!(state.needs_installation("example", &state.source, &"2.0.post1".parse()?)?);
    assert!(state.needs_installation("another", &state.source, &"2.0".parse()?).is_err());
    Ok(())
}

#[test]
fn preserves_the_recovery_boundary_across_switch_and_restart() -> Result<()> {
    use upmyapp::state::Stage;

    let directory = tempfile::tempdir()?;
    for stage in [Stage::HookBootstrap, Stage::HookBefore, Stage::HookAfter, Stage::SvcStart, Stage::PkgRemove] {
        let mut state = State::default();
        state.begin(Origin::Cli, "update", None)?;
        state.enter(directory.path(), Stage::SvcStop)?;
        assert!(!State::load(directory.path())?.recovery_required);
        assert!(state.begin(Origin::Api, "update", None).is_err());

        state.enter(directory.path(), stage)?;
        let mut interrupted = State::load(directory.path())?;
        assert!(interrupted.recovery_required);
        interrupted.enter(directory.path(), Stage::VerSwap)?;
        assert!(State::load(directory.path())?.recovery_required);
    }
    Ok(())
}
