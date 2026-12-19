//! Platform tags and executable checks use the target architecture, not the build host.
pub(crate) use std::env::consts::ARCH;

#[cfg(not(all(target_os = "linux", target_env = "gnu", target_endian = "little",
    target_pointer_width = "64", any(target_arch = "x86_64", target_arch = "aarch64"))))]
compile_error!("UMA requires Linux with glibc on x86-64 or ARM64");

pub(crate) fn is_native_executable(data: &[u8]) -> bool {
    let machine = if cfg!(target_arch = "aarch64") { 183 } else { 62 };
    data.len() >= 64 && data.starts_with(b"\x7fELF\x02\x01\x01")
        && matches!(data[16..20], [2 | 3, 0, arch, 0] if arch == machine)
}

pub(crate) fn supports_wheel(filename: &str) -> bool {
    let Some((_, platforms)) = filename.strip_suffix(".whl").and_then(|base| base.rsplit_once('-')) else {
        return false;
    };
    platforms.split('.').any(|tag| {
        if tag == "any" {
            return true;
        }
        let Some(platform) = tag.strip_suffix(ARCH).and_then(|prefix| prefix.strip_suffix('_')) else {
            return false;
        };
        matches!(platform, "linux" | "manylinux2014")
            || (ARCH == "x86_64" && matches!(platform, "manylinux1" | "manylinux2010"))
            || platform.strip_prefix("manylinux_2_").is_some_and(|minor| minor.parse::<u16>().is_ok())
    })
}
