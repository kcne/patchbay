//! The pinned, prebuilt libghostty-vt, fetched without Zig.
//!
//! `.github/workflows/libghostty-vt.yml` builds the archives; `vt.sha256` beside
//! this crate holds the only checksums `just vt` accepts.

use std::fs::{self, File};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

/// What [`fetch`] found.
#[non_exhaustive]
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Downloaded, checked and unpacked.
    Fetched,
    /// The pinned library was already there.
    AlreadyThere,
}

/// The `vt-1.1.0` release the workflow publishes; the workflow spells it too.
const VERSION: &str = "1.1.0";
const RELEASES: &str = "https://github.com/kcne/patchbay/releases/download";
/// Holds the checksum of what is in `dest`.
const STAMP: &str = ".sha256";

/// The target of this machine, as the release archives name it.
pub fn host_target() -> Result<&'static str> {
    match (std::env::consts::ARCH, std::env::consts::OS) {
        ("aarch64", "macos") => Ok("aarch64-apple-darwin"),
        ("x86_64", "linux") => Ok("x86_64-unknown-linux-gnu"),
        (arch, os) => bail!("no prebuilt libghostty-vt for {arch}-{os}"),
    }
}

/// `just vt`: this machine's library into `<root>/target/vt`, where
/// `.cargo/config.toml` points the bindings.
pub fn run(root: &Path) -> Result<()> {
    let pins_path = root.join("tools/xtask/vt.sha256");
    let pins = fs::read_to_string(&pins_path)
        .with_context(|| format!("reading {}", pins_path.display()))?;
    let dest = root.join("target/vt");
    match fetch(&pins, host_target()?, &dest, curl)? {
        Outcome::Fetched => println!("vt: libghostty-vt {VERSION} in {}", dest.display()),
        Outcome::AlreadyThere => println!("vt: libghostty-vt {VERSION} is already there"),
    }
    Ok(())
}

/// Puts the library for `target` that `pins` names into `dest`, as `lib/` and
/// `include/`. `download` writes what is at a URL to a file.
///
/// A failure leaves nothing in `dest`, not even a library pinned earlier.
pub fn fetch(
    pins: &str,
    target: &str,
    dest: &Path,
    download: impl FnOnce(&str, &Path) -> Result<()>,
) -> Result<Outcome> {
    let archive = format!("libghostty-vt-{VERSION}-{target}.tar.gz");
    let Some(pinned) = checksum_of(pins, &archive) else {
        bail!(
            "no checksum for {archive} in tools/xtask/vt.sha256: run the `libghostty-vt` \
             workflow on GitHub and commit the SHA256SUMS of its release"
        );
    };
    // A second run in the same checkout waits here, then finds the library.
    // The lock is on the folder itself and ends with this function.
    let parent = dest.parent().context("no folder to unpack into")?;
    fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    let lock = File::open(parent).with_context(|| format!("opening {}", parent.display()))?;
    lock.lock()
        .with_context(|| format!("locking {}", parent.display()))?;
    if is_there(dest, pinned) {
        return Ok(Outcome::AlreadyThere);
    }
    remove_dir(dest)?;

    // Everything happens beside `dest`, which appears only when it is whole.
    let part = dest.with_extension("part");
    remove_dir(&part)?;
    let url = format!("{RELEASES}/libghostty-vt-{VERSION}/{archive}");
    let fetched = unpack(&part, &url, &archive, pinned, download).and_then(|unpacked| {
        fs::rename(&unpacked, dest).with_context(|| format!("moving into {}", dest.display()))
    });
    remove_dir(&part)?;
    fetched?;
    Ok(Outcome::Fetched)
}

/// Downloads `url` into `part`, checks it and unpacks it; returns the folder.
fn unpack(
    part: &Path,
    url: &str,
    archive: &str,
    pinned: &str,
    download: impl FnOnce(&str, &Path) -> Result<()>,
) -> Result<PathBuf> {
    let out = part.join("out");
    fs::create_dir_all(&out).with_context(|| format!("creating {}", out.display()))?;
    let file = part.join(archive);
    download(url, &file)?;
    let actual = sha256(&file)?;
    if actual != pinned {
        bail!("SHA-256 mismatch for {archive}: expected {pinned}, got {actual}");
    }
    let status = Command::new("tar")
        .arg("-xzf")
        .arg(&file)
        .arg("-C")
        .arg(&out)
        .status()
        .context("running tar")?;
    if !status.success() {
        bail!("tar could not unpack {archive}");
    }
    fs::write(out.join(STAMP), pinned).context("writing the stamp")?;
    Ok(out)
}

/// The checksum `pins` (the `shasum` format) has for `archive`.
fn checksum_of<'a>(pins: &'a str, archive: &str) -> Option<&'a str> {
    pins.lines()
        .filter_map(|line| line.split_once(char::is_whitespace))
        .find(|(_, name)| name.trim_start().trim_start_matches('*') == archive)
        .map(|(sum, _)| sum)
}

fn is_there(dest: &Path, pinned: &str) -> bool {
    fs::read_to_string(dest.join(STAMP)).is_ok_and(|stamp| stamp == pinned)
        && dest.join("lib/libghostty-vt.a").is_file()
        && dest.join("include/ghostty/vt.h").is_file()
}

fn remove_dir(dir: &Path) -> Result<()> {
    match fs::remove_dir_all(dir) {
        Err(error) if error.kind() != ErrorKind::NotFound => {
            Err(error).with_context(|| format!("removing {}", dir.display()))
        }
        _ => Ok(()),
    }
}

fn sha256(file: &Path) -> Result<String> {
    // macOS and Linux both have `shasum`.
    let output = Command::new("shasum")
        .args(["-a", "256"])
        .arg(file)
        .output()
        .context("running shasum")?;
    if !output.status.success() {
        bail!("shasum failed on {}", file.display());
    }
    let text = String::from_utf8(output.stdout).context("reading shasum's output")?;
    let sum = text.split_whitespace().next();
    sum.map(str::to_owned).context("shasum printed nothing")
}

fn curl(url: &str, to: &Path) -> Result<()> {
    let status = Command::new("curl")
        .args(["--fail", "--location", "--silent", "--show-error"])
        .arg("--output")
        .arg(to)
        .arg(url)
        .status()
        .context("running curl")?;
    if !status.success() {
        bail!("could not download {url}");
    }
    Ok(())
}
