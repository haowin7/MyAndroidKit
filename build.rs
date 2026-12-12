use std::env;
use std::fs;
use std::io::Read;
use std::path::PathBuf;

const SCRCPY_WIN64_URL: &str =
    "https://github.com/Genymobile/scrcpy/releases/download/v5.1/scrcpy-win64-v5.1.zip";

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR is required"));
    let bundle_path = out_dir.join("scrcpy-win64.zip");

    if let Ok(bytes) = env::var("SCRCPY_BUNDLE_PATH") {
        let path = PathBuf::from(bytes);
        let bytes = fs::read(&path).unwrap_or_else(|error| {
            panic!("Could not read SCRCPY_BUNDLE_PATH {}: {error}", path.display())
        });
        fs::write(&bundle_path, bytes).expect("Could not cache scrcpy bundle");
        return;
    }

    if let Ok(response) = ureq::get(SCRCPY_WIN64_URL)
        .set("User-Agent", "MyAndroidKit")
        .timeout(std::time::Duration::from_secs(120))
        .call()
    {
        let mut bytes = Vec::new();
        if response
            .into_reader()
            .read_to_end(&mut bytes)
            .is_ok()
        {
            fs::write(&bundle_path, bytes).expect("Could not cache scrcpy bundle");
            return;
        }
    }

    panic!(
        "Could not download scrcpy. Set SCRCPY_BUNDLE_PATH to a local scrcpy-win64 ZIP."
    );
}
