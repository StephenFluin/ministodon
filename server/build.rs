// The web app is compiled into the binary. If it has not been built yet (`cargo test` on a
// fresh checkout), embed an empty folder so the server still compiles; it then serves the
// API and federation only.
fn main() {
    let dist = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../web/dist/web/browser");
    std::fs::create_dir_all(&dist).expect("creating web/dist/web/browser");
    println!("cargo:rerun-if-changed={}", dist.display());
}
