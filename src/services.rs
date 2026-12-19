//! Shared UMA units. Never edit the host's Avahi configuration.
use std::fs;
use std::path::Path;

use anyhow::{Result, ensure};

use crate::files::{APPS, lock, remove_file, secure_directory};
use crate::network::{Network, app_host};
use crate::state::write_atomic;
use crate::system::{command, control, inspect};

const SYSTEMD: &str = "/etc/systemd/system";
const TIMER: &str = "uma-renew.timer";
const UNITS: [(&str, &str); 3] = [
    ("uma-renew.service", "[Unit]
Description=Renew UMA application certificates
[Service]
Type=oneshot
ExecStart=/usr/local/bin/uma _renew
"),
    (TIMER, "[Unit]
Description=Check UMA application certificates daily
[Timer]
OnCalendar=daily
Persistent=yes
[Install]
WantedBy=timers.target
"),
    ("uma-mdns@.service", "[Unit]
Description=Publish the UMA name for %i
After=avahi-daemon.service %i.service
Wants=avahi-daemon.service
BindsTo=%i.service
PartOf=%i.service
[Service]
Type=exec
DynamicUser=yes
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
EnvironmentFile=/opt/uma/apps/%i/mdns.env
ExecStart=/usr/bin/avahi-publish -a -R ${HOST} ${ADDRESS}
ExecStartPost=/usr/local/bin/uma _verify-mdns ${HOST} ${ADDRESS}
[Install]
WantedBy=%i.service
"),
];

fn install_units(units: &[(&str, &str)]) -> Result<()> {
    let _guard = lock(".resources", false)?;
    let directory = Path::new(SYSTEMD);
    secure_directory(directory)?;
    let mut changed = false;
    for &(name, content) in units {
        let path = directory.join(name);
        if path.symlink_metadata().is_ok() {
            ensure!(path.symlink_metadata()?.is_file() && fs::read(&path)? == content.as_bytes(),
                "Refusing to overwrite {name}");
        } else {
            let probe = name.replace("@.service", "@probe.service");
            let output = command("/usr/bin/systemctl").args(["show", "-p", "LoadState", "--value", &probe]).output()?;
            ensure!(output.stdout == b"not-found\n", "Unit name unavailable: {name}");
            write_atomic(&path, content.as_bytes(), 0o644)?;
            changed = true;
        }
    }
    if changed {
        control(&["daemon-reload"])?;
    }
    Ok(())
}

pub(crate) fn enable_renewal() -> Result<()> {
    install_units(&UNITS[..2])?;
    let timer = inspect(TIMER)?;
    if !timer.active || !timer.enabled {
        control(&["enable", "--now", TIMER])?;
    }
    Ok(())
}

pub(crate) fn remove_shared_units() -> Result<()> {
    for &(name, content) in UNITS.iter().rev() {
        let path = Path::new(SYSTEMD).join(name);
        if path.try_exists()? && path.symlink_metadata()?.is_file() && fs::read(&path)? == content.as_bytes() {
            if name == TIMER {
                control(&["disable", "--now", TIMER])?;
            }
            fs::remove_file(path)?;
        }
    }
    control(&["daemon-reload"])
}

pub(crate) fn check_mdns(app: &str, units: &[String]) -> Result<()> {
    ensure!(units.contains(&format!("{app}.service")), "mDNS requires the main application service");
    ensure!(Path::new("/usr/bin/avahi-publish").is_file() && Path::new("/usr/bin/avahi-resolve-host-name").is_file()
        && command("/usr/bin/systemctl").args(["is-active", "--quiet", "avahi-daemon.service"]).status()?.success(),
        "mDNS requires avahi-utils and a running avahi-daemon");
    Ok(())
}

pub(crate) fn set_mdns(app: &str, network: Option<&Network>) -> Result<()> {
    let unit = format!("uma-mdns@{app}.service");
    let path = Path::new(APPS).join(app).join("mdns.env");
    if let Some(settings) = network.filter(|settings| settings.mdns) {
        install_units(&UNITS[2..])?;
        let data = format!("HOST={}\nADDRESS={}\n", app_host(app), settings.bind);
        write_atomic(&path, data.as_bytes(), 0o600)?;
        control(&["enable", &unit])?;
    } else if path.try_exists()? {
        control(&["disable", "--now", &unit])?;
        remove_file(&path)?;
    }
    Ok(())
}

pub(crate) fn check_publication(app: &str, network: Option<&Network>) -> Result<()> {
    if network.is_some_and(|settings| settings.mdns) && inspect(&format!("{app}.service"))?.active {
        let unit = format!("uma-mdns@{app}.service");
        control(&["start", &unit])?;
        ensure!(inspect(&unit)?.active, "Could not publish the mDNS name; check for conflicts");
    }
    Ok(())
}

/// Run under the publisher's unprivileged systemd account after starting Avahi publication.
pub fn verify_mdns(host: &str, address: std::net::IpAddr) -> Result<()> {
    let family = if address.is_ipv4() { "-4" } else { "-6" };
    let output = command("/usr/bin/avahi-resolve-host-name").args([family, "--", host]).output()?;
    ensure!(output.status.success() && std::str::from_utf8(&output.stdout)?.split_whitespace().nth(1)
        .and_then(|value| value.parse().ok()) == Some(address), "Could not verify mDNS name; check for conflicts");
    Ok(())
}
