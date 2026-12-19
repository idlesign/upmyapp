//! Publish application names through Avahi without editing host configuration.
use std::path::Path;

use anyhow::{Result, ensure};

use super::{Network, app_host};
use crate::system::command;
use crate::system::files::{APPS, remove_file, write_atomic};
use crate::system::services::install_mdns_unit;
use crate::system::systemd::{control, inspect};

pub(crate) fn check_mdns(app: &str, units: &[String]) -> Result<()> {
    ensure!(units.contains(&format!("{app}.service")), "mDNS requires the main application service");
    ensure!(Path::new("/usr/bin/avahi-publish").is_file() && Path::new("/usr/bin/avahi-resolve-host-name").is_file()
        && command("/usr/bin/systemctl").args(["is-active", "--quiet", "avahi-daemon.service"]).status()?.success(),
        "mDNS requires avahi-utils and a running avahi-daemon");
    Ok(())
}

/// Prepare shared resources after approval, before any hooks or service interruptions.
pub(crate) fn prepare_mdns(network: Option<&Network>) -> Result<()> {
    if network.is_some_and(|settings| settings.mdns) {
        install_mdns_unit()?;
    }
    Ok(())
}

pub(crate) fn set_mdns(app: &str, network: Option<&Network>) -> Result<()> {
    let unit = format!("uma-mdns@{app}.service");
    let path = Path::new(APPS).join(app).join("mdns.env");
    if let Some(settings) = network.filter(|settings| settings.mdns) {
        let data = format!(include_str!("templates/mdns.env"), host = app_host(app), address = settings.bind);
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
