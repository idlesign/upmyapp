use chrono::Utc;

fn main() {
    println!("cargo::rerun-if-changed=src");
    println!("cargo::rerun-if-changed=Cargo.toml");
    println!("cargo::rerun-if-changed=Cargo.lock");
    println!("cargo::rustc-env=UMA_BUILD_TIME={}", Utc::now().format("%y%m%d%H%M"));
}
