use std::process::Command;

use anyhow::Result;
use upmyapp::manifest::{Local, Manifest};
use upmyapp::network::{Network, Overrides};

#[test]
fn distinguishes_unmanaged_networks_from_local_defaults() -> Result<()> {
    let unmanaged = Manifest::parse(b"name: ledger\ncomponents: {ledger: {cmd: serve}}")?;
    let local = Local::default();
    assert!(Network::resolve(&unmanaged, &local)?.is_none());
    let configured = serde_yaml_ng::from_str("network: {port: 9000}")?;
    assert!(Network::resolve(&unmanaged, &configured).unwrap_err().to_string().contains("does not declare"));

    let manifest = Manifest::parse(b"name: ledger\ncomponents: {ledger: {cmd: serve}}\nnetwork: {}")?;
    let settings = Network::resolve(&manifest, &local)?.unwrap();
    assert_eq!(settings.bind.to_string(), "127.0.0.1");
    assert_eq!(settings.hosts, ["127.0.0.1", "localhost"]);
    assert!(!settings.https && !settings.mdns);
    assert_eq!(Network::resolve(&manifest, &configured)?.unwrap().port, 9000);
    Ok(())
}

#[test]
fn restricts_package_network_defaults_and_certificate_names() -> Result<()> {
    for invalid in [
        "network: {bind: 0.0.0.0}", "network: {bind: 192.0.2.1}", "network: {port: 0}",
        "network: {mdns: true}", "network: {https: sometimes}",
        "generate: {tls: {type: certificate, hosts: [example.org]}}",
        "generate: {tls: {type: certificate, hosts: [other.local]}}",
    ] {
        let input = format!("name: ledger\ncomponents: {{ledger: {{cmd: serve}}}}\n{invalid}");
        assert!(Manifest::parse(input.as_bytes()).is_err(), "{invalid}");
    }
    let manifest = Manifest::parse(b"name: ledger\ncomponents: {ledger: {cmd: serve}}\nnetwork: {https: auto}")?;
    for invalid in ["hosts: [example.org]", "hosts: [other.local]", "hosts: []", "hosts: [127.0.0.2]", "mdns: true"] {
        let local = serde_yaml_ng::from_str(&format!("network: {{{invalid}}}"))?;
        assert!(Network::resolve(&manifest, &local).is_err(), "{invalid}");
    }
    let local = serde_yaml_ng::from_str("network: {hosts: [ledger.local], https: true}")?;
    let settings = Network::resolve(&manifest, &local)?.unwrap();
    assert_eq!(settings.hosts, ["ledger.local"]);
    assert!(settings.https);
    Ok(())
}

#[test]
fn rejects_unsafe_or_unknown_overrides_before_sudo() -> Result<()> {
    Overrides::parse(&["network.https=auto", "network.hosts=[ledger.local, 192.168.1.15]", "update=false"])?;
    assert!(Overrides::parse(&["network.port=0"]).unwrap_err().to_string().contains("Invalid network port"));
    let directory = tempfile::tempdir()?;
    for action in ["configure", "up"] {
        for invalid in ["network.port=8000", "network.bind=*",
            "network.typo=true", "sources.pypi=https://example.org/simple/", "network=[]",
            "network={port: 80}", "update=null", "env.PATH=other", "update=1"] {
            let result = Command::new(env!("CARGO_BIN_EXE_uma"))
                .current_dir(directory.path()).args([action, "ledger", "--set", "network.port=8443", "--set", invalid]).output()?;
            assert!(!result.status.success());
            let message = String::from_utf8(result.stderr)?;
            assert!(message.contains("setting") || message.contains("value"), "{invalid}: {message}");
            assert!(!message.contains("sudo"));
        }
    }
    Ok(())
}
