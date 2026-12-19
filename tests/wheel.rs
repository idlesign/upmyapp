use std::fs::{self, File, Permissions};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use anyhow::Result;
use sha2::{Digest, Sha256};
use upmyapp::source::{Index, Target, Wheel};
use upmyapp::Reason;
use zip::{ZipWriter, write::SimpleFileOptions};

const MANIFEST_PATH: &str = "reports-1.0.dist-info/extra_metadata/uma/uma.yml";
const MANIFEST: &str = "name: reports\ncomponents:\n  reports:\n    cmd: serve\n";

fn create_wheel(path: &Path, resource: &str, manifest: &str) -> Result<()> {
    write_wheel(path, "reports", &[(resource, manifest)])
}

fn write_wheel(path: &Path, package: &str, resources: &[(&str, &str)]) -> Result<()> {
    let mut archive = ZipWriter::new(File::create(path)?);
    let mut record = String::new();
    for (name, data) in [
        ("reports.py", "def serve():\n    print('Reports')\n"),
        ("reports-1.0.dist-info/METADATA", "Metadata-Version: 2.1\nName: reports\nVersion: 1.0\nRequires-Python: >=3.10\n\n"),
        ("reports-1.0.dist-info/WHEEL", "Wheel-Version: 1.0\nGenerator: test\nRoot-Is-Purelib: true\nTag: py3-none-any\n"),
        ("reports-1.0.dist-info/entry_points.txt", "[console_scripts]\nreports = reports:serve\n"),
    ].into_iter().chain(resources.iter().copied()) {
        let name = name.replace("reports", package);
        let data = data.replace("reports", package);
        archive.start_file(name.as_str(), SimpleFileOptions::default())?;
        archive.write_all(data.as_bytes())?;
        record.push_str(&format!("{name},,\n"));
    }
    archive.start_file(format!("{package}-1.0.dist-info/RECORD"), SimpleFileOptions::default())?;
    archive.write_all(record.as_bytes())?;
    archive.finish()?;
    Ok(())
}

#[test]
fn requires_manifest_in_target_distribution() -> Result<()> {
    let temporary = tempfile::tempdir()?;
    let path = temporary.path().join("reports-1.0-py3-none-any.whl");
    create_wheel(&path, "other/extra_metadata/uma/uma.yml", MANIFEST)?;
    let error = Wheel::load(&Target::Local(path)).err().unwrap();
    assert_eq!(Reason::from_error(&error), Reason::PackageInvalidManifest);
    assert!(error.to_string().contains("Missing uma.yml"));
    Ok(())
}

#[test]
fn rejects_local_wheels_for_another_architecture() -> Result<()> {
    let temporary = tempfile::tempdir()?;
    let foreign = if std::env::consts::ARCH == "aarch64" { "x86_64" } else { "aarch64" };
    let path = temporary.path().join(format!("reports-1.0-py3-none-linux_{foreign}.whl"));
    create_wheel(&path, MANIFEST_PATH, MANIFEST)?;

    let error = Wheel::load(&Target::Local(path)).err().unwrap();
    assert!(error.to_string().contains("Expected a universal or Linux"));
    Ok(())
}

#[test]
fn validates_packaged_manifest_and_service_resources() -> Result<()> {
    let temporary = tempfile::tempdir()?;
    let path = temporary.path().join("reports-1.0-py3-none-any.whl");
    let validate = || Command::new(env!("CARGO_BIN_EXE_uma"))
        .current_dir(temporary.path()).arg("validate").arg(&path).output();
    create_wheel(&path, MANIFEST_PATH, MANIFEST)?;
    assert!(validate()?.status.success());

    create_wheel(&path, MANIFEST_PATH, "name: reports\ncomponents: {worker: {}}")?;
    let missing = validate()?;
    assert!(!missing.status.success());
    assert!(String::from_utf8(missing.stderr)?.contains("worker.service"));

    create_wheel(&path, MANIFEST_PATH, &format!("{MANIFEST}uma_required: '999.0.0'\n"))?;
    let incompatible = validate()?;
    assert!(!incompatible.status.success());
    assert!(String::from_utf8(incompatible.stderr)?.contains("requires UMA 999.0.0"));
    let error = Wheel::load(&Target::Local(path)).err().unwrap();
    assert_eq!(Reason::from_error(&error), Reason::UmaVersionMismatch);
    Ok(())
}

#[test]
#[ignore = "Explicit offline integration check with uv and system Python"]
fn installs_local_wheel_in_an_isolated_release() -> Result<()> {
    let temporary = tempfile::tempdir()?;
    let base = temporary.path();
    let path = base.join("reports-1.0-py3-none-any.whl");
    create_wheel(&path, MANIFEST_PATH, MANIFEST)?;
    let wheel = Wheel::load(&Target::Local(path.clone()))?;
    fs::write(&path, "replaced after approval")?;
    let uv = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|dir| dir.join("uv")).find(|file| file.is_file()).unwrap();
    let executable = base.join("offline-uv");
    fs::write(&executable, format!(
        "#!/bin/sh\nexport UV_OFFLINE=1 UV_FIND_LINKS=\"$(dirname \"$0\")\"\nexec \"{}\" --no-managed-python \"$@\"\n", uv.display()))?;
    fs::set_permissions(&executable, Permissions::from_mode(0o755))?;

    let release = base.join("release");
    wheel.prepare(&executable, &base.join("python"), &release, &Index::default())?;
    let output = Command::new(release.join("bin/reports")).current_dir(base).output()?;
    assert!(output.status.success());
    assert_eq!(output.stdout, b"Reports\n");
    let python = fs::read_dir(release.join("lib"))?.next().unwrap()?.path();
    assert_eq!(fs::read(python.join("site-packages/reports-1.0.dist-info/extra_metadata/uma/uma.yml"))?,
        wheel.resources["uma.yml"]);

    let lock_path = "reports-1.0.dist-info/extra_metadata/uma/uv.lock";
    let lock = r#"version = 1
revision = 5
requires-python = ">=3.10"

[[package]]
name = "reports"
version = "1.0"
source = { editable = "." }
"#;
    let install = |data: &str, destination: &str| -> Result<()> {
        write_wheel(&path, "reports", &[(MANIFEST_PATH, MANIFEST), (lock_path, data)])?;
        let package = Wheel::load(&Target::Local(path.clone()))?;
        assert!(!package.resources.contains_key("uv.lock"));
        package.prepare(&executable, &base.join("python"), &base.join(destination), &Index::default())
    };
    install(lock, "locked")?;
    assert!(base.join("locked/bin/reports").is_file());
    for invalid in ["broken", &lock.replace("reports", "another")] {
        assert!(install(invalid, "invalid").unwrap_err().to_string().contains("Cannot export uv.lock"));
        assert!(!base.join("invalid").exists());
    }
    let local = format!(r#"{lock}dependencies = [{{ name = "other" }}]

[[package]]
name = "other"
version = "1.0"
source = {{ editable = "../other" }}
"#);
    assert!(install(&local, "invalid").unwrap_err().to_string().contains("pinned registry"));

    let filename = "other-1.0-py3-none-any.whl";
    let library = base.join(filename);
    write_wheel(&library, "other", &[])?;
    let checksum = format!("{:x}", Sha256::digest(fs::read(library)?));
    let registry = local.replace(r#"{ editable = "../other" }"#, &format!(r#"{{ registry = "https://pypi.org/simple" }}
wheels = [{{ url = "https://files.pythonhosted.org/{filename}", hash = "sha256:{checksum}" }}]"#));
    install(&registry, "pinned")?;
    assert!(base.join("pinned/bin/other").is_file());
    let tampered = registry.replace(&checksum, &"0".repeat(64));
    assert!(install(&tampered, "tampered").unwrap_err().to_string().contains("uv pip failed"));
    Ok(())
}
