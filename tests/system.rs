use std::collections::BTreeMap;
use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

use anyhow::Result;
use upmyapp::{manifest::Manifest, system::Layout};

#[test]
#[ignore = "Isolated systemd unit verification; requires systemd-analyze"]
fn verifies_application_and_socket_units_without_running_them() -> Result<()> {
    let root = tempfile::tempdir()?;
    let units = root.path().join("etc/systemd/system");
    fs::create_dir_all(&units)?;
    for target in ["sysinit", "basic", "network", "multi-user", "sockets", "shutdown"] {
        fs::write(units.join(format!("{target}.target")), "[Unit]\nDefaultDependencies=no\n")?;
    }
    for path in ["usr/local/bin/uma", "opt/example/bin/example"] {
        let executable = root.path().join(path);
        fs::create_dir_all(executable.parent().unwrap())?;
        fs::write(&executable, "#!/bin/sh\nexit 1\n")?;
        fs::set_permissions(executable, Permissions::from_mode(0o755))?;
    }
    let manifest = Manifest::parse(b"name: example\ncomponents: {example: {cmd: serve}}\n")?;
    let layout = Layout::build(&manifest, &BTreeMap::new())?;
    for (name, data) in layout.files {
        fs::write(root.path().join(name.trim_start_matches('/')), data)?;
    }

    let result = Command::new("systemd-analyze")
        .arg(format!("--root={}", root.path().display()))
        .args(["verify", "example.service", "uma-example.socket", "uma-example@.service"])
        .output()?;
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    Ok(())
}
