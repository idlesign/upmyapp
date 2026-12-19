//! Shared UMA units. Never edit the host's Avahi configuration.
use std::fs;
use std::path::Path;

use anyhow::{Result, ensure};

use super::accounts::{ensure_publisher, remove_publisher};
use super::files::{lock, secure_directory, write_atomic};
use super::systemd::{SYSTEMD, check_unit_available, control, inspect};

pub use crate::network::mdns::verify_mdns;

const TIMER: &str = "uma-renew.timer";
const MDNS: &str = "uma-mdns@.service";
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
    (MDNS, "[Unit]
Description=Publish the UMA name for %i
After=avahi-daemon.service %i.service
Wants=avahi-daemon.service
BindsTo=%i.service
PartOf=%i.service
[Service]
Type=exec
User=uma-mdns
Group=uma-mdns
PrivateTmp=yes
RestrictSUIDSGID=yes
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
EnvironmentFile=/opt/uma/apps/%i/mdns.env
ExecStart=/usr/bin/avahi-publish -f -a -R ${HOST} ${ADDRESS}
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
        if name == MDNS {
            ensure_publisher()?;
        }
        if let Ok(metadata) = path.symlink_metadata() {
            ensure!(metadata.is_file(), "Refusing to overwrite {name}");
            if fs::read(&path)? == content.as_bytes() {
                continue;
            }
            // UMA owns the publisher template. Administrator overrides belong in drop-ins.
            ensure!(name == MDNS, "Refusing to overwrite {name}");
        } else {
            check_unit_available(name)?;
        }
        write_atomic(&path, content.as_bytes(), 0o644)?;
        changed = true;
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
    control(&["daemon-reload"])?;
    remove_publisher()
}

pub(crate) fn install_mdns_unit() -> Result<()> {
    install_units(&UNITS[2..])
}
