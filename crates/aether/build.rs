use std::{env, fmt::Write as _, fs, io, path::PathBuf};

use sha2::{Digest, Sha256};
use topcoat::tailwind::{BuildConfig, ExecutableSource};

const VERSION: &str = "4.3.2";

// Release assets from https://github.com/tailwindlabs/tailwindcss/releases/tag/v4.3.2.
fn asset() -> io::Result<(&'static str, &'static str)> {
    match (env::consts::OS, env::consts::ARCH) {
        ("macos", "aarch64") => Ok((
            "macos-arm64",
            "b800b0659dc64b9f03ede5660244d9415d777d5739ae2889280877ca37be742a",
        )),
        ("macos", "x86_64") => Ok((
            "macos-x64",
            "cef8f110471e889c3c4409055cf8aff33076f58a081867b0dfc6534b290bfbb0",
        )),
        ("linux", "aarch64") => Ok((
            "linux-arm64",
            "394ddccc2402cfa3abd97dfba56f3587781a3d6e6ce66e65ceada14beb7664b8",
        )),
        ("linux", "x86_64") => Ok((
            "linux-x64",
            "5036c4fb4328e0bcdbb6065c70d8ac9452e0d4c947113a788a8f94fd390425c1",
        )),
        ("windows", "x86_64") => Ok((
            "windows-x64.exe",
            "224a62a8351d3b8da9d950a4eb1d7176dc901dc4735b47f816f3dfcbc67d8654",
        )),
        _ => Err(io::Error::other("no verified Tailwind CLI for this build host")),
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (platform, expected) = asset()?;
    ExecutableSource::Github {
        version: VERSION.to_owned(),
        checksum: Some(format!("sha256:{expected}")),
    }
    .resolve()?;
    let cache = topcoat_core::cache::cache_dir("tailwind")
        .or_else(|| env::var_os("OUT_DIR").map(PathBuf::from))
        .ok_or_else(|| io::Error::other("missing Tailwind cache directory"))?;
    let binary = cache.join(format!("tailwindcss-{VERSION}-{platform}"));
    // Topcoat checks new downloads. Check older cache entries as well.
    let mut actual = String::new();
    for byte in Sha256::digest(fs::read(&binary)?) {
        write!(actual, "{byte:02x}")?;
    }
    if actual != expected {
        return Err(io::Error::other(format!(
            "Tailwind checksum mismatch. Remove {} and build again.",
            binary.display()
        ))
        .into());
    }
    BuildConfig::new().executable(binary).input("styles.css").render()?;
    Ok(())
}
