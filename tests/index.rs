use std::env::consts::ARCH;

use anyhow::Result;
use serde_json::json;
use upmyapp::manifest::{Local, Manifest};
use upmyapp::source::{Index, Source, Target};

#[test]
fn selects_local_manifest_or_package_source() -> Result<()> {
    let manifest = Manifest::parse(b"name: app\ncomponents: {worker: {cmd: run}}\nsources: {pypi: https://vendor/simple/}")?;
    let local: Local = serde_yaml_ng::from_str("sources: {pypi: https://mirror/simple/}")?;
    let package = Source::PyPi { index: Index::default() };
    let developer = manifest.sources.as_ref();

    assert!(local.update);
    for origin in [Source::Local, package] {
        assert_eq!(origin.resolve(None, None), origin);
        assert_eq!(origin.resolve(None, developer).index().unwrap().url(), "https://vendor/simple/");
        let selected = origin.resolve(local.sources.as_ref(), developer);
        assert_eq!(selected.index().unwrap().url(), "https://mirror/simple/");
    }
    Ok(())
}

#[test]
fn parses_explicit_https_project_with_optional_version() -> Result<()> {
    let index = Index::try_from("https://mirror.example:8443/team/simple/".to_owned())?;
    for (suffix, version) in [("/", None), ("", None), ("==1.2", Some("1.2".parse()?))] {
        let target = format!("pypi:https://mirror.example:8443/team/simple/My_App{suffix}");
        assert_eq!(target.parse::<Target>()?, Target::PyPi { package: "my-app".into(), version, index: index.clone() });
    }

    for invalid in ["pypi:http://host/simple/app", "pypi:https://host/", "pypi:https://user:pass@host/app",
        "pypi:https://host/app?version=1", "pypi:https://host/app#secret", "pypi:https://host/simple/../",
        "pypi:https://host/app==", "https://host/app.whl"] {
        assert!(invalid.parse::<Target>().is_err(), "{invalid}");
    }
    Ok(())
}

#[test]
fn rejects_invalid_sources_in_both_files() {
    for sources in ["{}", "{pypi: http://host/}", "{pypi: https://user:password@host/}", "{git: https://host/}"] {
        let config = format!("sources: {sources}");
        let manifest = format!("name: app\ncomponents: {{worker: {{cmd: run}}}}\n{config}");
        assert!(Manifest::parse(manifest.as_bytes()).is_err());
        assert!(serde_yaml_ng::from_str::<Local>(&config).is_err());
    }
}

#[test]
fn normalizes_only_https_indexes_without_secrets() -> Result<()> {
    let index = Index::try_from("https://packages.example:8443/group/simple".to_owned())?;
    assert_eq!(index.url(), "https://packages.example:8443/group/simple/");
    assert_eq!(serde_json::from_slice::<Index>(&serde_json::to_vec(&index)?)?, index);

    for invalid in ["http://packages.example", "file:///tmp", "https://reader:password@example.org",
        "https://example.org/simple?token=123", "https://example.org/#fragment"] {
        assert!(Index::try_from(invalid.to_owned()).is_err());
    }
    Ok(())
}

#[test]
fn selects_private_release_by_version_and_platform() -> Result<()> {
    let index = Index::try_from("https://packages.example/simple/".to_owned())?;
    let hash = "a".repeat(64);
    let mut files = Vec::new();
    for (filename, yanked) in [
        ("my_app-1.9-py3-none-any.whl", false),
        ("my_app-1.10-py3-none-any.whl", false),
        ("my_app-2.0-py3-none-win_amd64.whl", false),
        ("my_app-3.0-py3-none-any.whl", true),
        ("another-4.0-py3-none-any.whl", false),
    ] {
        files.push(json!({"filename":filename, "url":format!("../../files/{filename}"),
            "hashes":{"sha256":hash}, "yanked":yanked}));
    }
    let listing = serde_json::to_vec(&json!({"name":"my_app","files":files}))?;

    assert_eq!(index.select("my-app", None, &listing)?.version.to_string(), "1.10");
    let requested = "1.9".parse()?;
    assert_eq!(index.select("my-app", Some(&requested), &listing)?.version, requested);
    assert!(index.select("my-app", Some(&"3.0".parse()?), &listing).is_err());
    Ok(())
}

#[test]
fn selects_only_native_linux_wheels() -> Result<()> {
    let index = Index::try_from("https://packages.example/simple/".to_owned())?;
    let hash = "a".repeat(64);
    let foreign = if ARCH == "aarch64" { "x86_64" } else { "aarch64" };
    let newer = format!("reports-2.0-py3-none-manylinux_2_28_{foreign}.whl");
    for tag in [format!("linux_{ARCH}"), format!("manylinux_2_28_{ARCH}"),
        format!("manylinux2014_{ARCH}.manylinux_2_17_{ARCH}.musllinux_1_1_{ARCH}")] {
        let native = format!("reports-1.0-py3-none-{tag}.whl");
        let listing = format!(r#"<a href="{native}#sha256={hash}">{native}</a>
            <a href="{newer}#sha256={hash}">{newer}</a>"#);

        assert_eq!(index.select("reports", None, listing.as_bytes())?.filename, native);
    }
    Ok(())
}

#[test]
fn rejects_untrusted_or_unverifiable_wheel_links() -> Result<()> {
    let index = Index::try_from("https://packages.example/simple/".to_owned())?;
    let hash = "a".repeat(64);
    let filename = "reports-2.0-py3-none-any.whl";
    for (link, message) in [
        (format!("//other.example/{filename}#sha256={hash}"), "Unexpected wheel URL"),
        (format!("http://packages.example/{filename}#sha256={hash}"), "Unexpected wheel URL"),
        (filename.to_owned(), "Missing wheel SHA-256"),
        (format!("{filename}#sha256=123"), "Invalid wheel SHA-256"),
    ] {
        let listing = format!(r#"<a href="{link}">{filename}</a>"#);
        let error = index.select("reports", None, listing.as_bytes()).err().unwrap();
        assert_eq!(error.to_string(), message);
    }
    Ok(())
}
