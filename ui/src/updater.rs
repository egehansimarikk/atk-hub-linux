//! Package-aware updater backed by GitHub Releases.
//!
//! Network and install work happens only when asked for (button click, or once
//! at startup when `[ui] update_check = true`), always on a short-lived thread,
//! never on the UI thread, and never touches the HID device. HTTP, archive
//! extraction and hashing shell out to `curl`, `tar` and `sha256sum`, so no TLS
//! stack is linked in. Failures (offline, rate limit, missing tools) are values,
//! never panics.
//!
//! System-owned binaries are never overwritten directly: `.deb`/`.rpm`/Arch
//! installs go through the package manager via `pkexec`; only a portable binary
//! or an AppImage the user owns is replaced in place (atomic rename).

use crate::i18n::t;
use serde::Deserialize;
use std::cmp::Ordering;
use std::fmt;
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

pub const REPO_API: &str = "https://api.github.com/repos/egehansimarikk/atk-hub-linux/releases/latest";
pub const RELEASES_PAGE: &str = "https://github.com/egehansimarikk/atk-hub-linux/releases/latest";
const DOWNLOAD_PREFIX: &str = "https://github.com/egehansimarikk/atk-hub-linux/releases/download/";
const BIN_NAMES: [&str; 1] = ["atk-hub-linux"];

// ------------------------------------------------------------------ errors

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateError {
    Offline(String),
    RateLimited,
    NotFound,
    Http(u16),
    MissingTool(&'static str),
    Parse(String),
    Verify(String),
    Install(String),
    Cancelled,
}

impl fmt::Display for UpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Offline(d) => write!(f, "{}{}", t!("GitHub'a ulaşılamadı (çevrimdışı olabilirsiniz)", "Could not reach GitHub (you may be offline)"), if d.is_empty() { String::new() } else { format!(": {d}") }),
            Self::RateLimited => write!(f, "{}", t!("GitHub istek sınırına takıldı; biraz sonra tekrar deneyin", "GitHub rate limit reached; try again in a little while")),
            Self::NotFound => write!(f, "{}", t!("Henüz yayımlanmış bir sürüm bulunamadı", "No release has been published yet")),
            Self::Http(c) => write!(f, "{}", t!(format!("GitHub beklenmeyen yanıt verdi (HTTP {c})"), format!("GitHub returned an unexpected response (HTTP {c})"))),
            Self::MissingTool(t) => write!(f, "{}", t!(format!("'{t}' komutu bulunamadı"), format!("command '{t}' not found"))),
            Self::Parse(d) => write!(f, "{}", t!(format!("Sürüm bilgisi okunamadı: {d}"), format!("Could not read release info: {d}"))),
            Self::Verify(d) => write!(f, "{}", t!(format!("Doğrulama başarısız: {d}"), format!("Verification failed: {d}"))),
            Self::Install(d) => write!(f, "{}", t!(format!("Kurulum başarısız: {d}"), format!("Installation failed: {d}"))),
            Self::Cancelled => write!(f, "{}", t!("Yetkilendirme iptal edildi", "Authorization cancelled")),
        }
    }
}

// ------------------------------------------------------------------ versions

/// Semantic version: `MAJOR.MINOR.PATCH[-pre][+build]`, optional leading `v`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    pub nums: [u64; 3],
    pub pre: Option<String>,
}

impl Version {
    pub fn parse(s: &str) -> Option<Version> {
        let s = s.trim().trim_start_matches(['v', 'V']);
        let s = s.split('+').next()?;
        let (core, pre) = match s.split_once('-') {
            Some((c, p)) if !p.is_empty() => (c, Some(p.to_string())),
            Some(_) => return None,
            None => (s, None),
        };
        let mut nums = [0u64; 3];
        let parts: Vec<&str> = core.split('.').collect();
        if parts.is_empty() || parts.len() > 3 {
            return None;
        }
        for (i, p) in parts.iter().enumerate() {
            if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            nums[i] = p.parse().ok()?;
        }
        Some(Version { nums, pre })
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.nums[0], self.nums[1], self.nums[2])?;
        if let Some(p) = &self.pre {
            write!(f, "-{p}")?;
        }
        Ok(())
    }
}

fn cmp_pre(a: &str, b: &str) -> Ordering {
    let (mut ai, mut bi) = (a.split('.'), b.split('.'));
    loop {
        match (ai.next(), bi.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) => {
                let o = match (x.parse::<u64>(), y.parse::<u64>()) {
                    (Ok(p), Ok(q)) => p.cmp(&q),
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    (Err(_), Err(_)) => x.cmp(y),
                };
                if o != Ordering::Equal {
                    return o;
                }
            }
        }
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        self.nums.cmp(&other.nums).then_with(|| match (&self.pre, &other.pre) {
            (None, None) => Ordering::Equal,
            (None, Some(_)) => Ordering::Greater, // a release outranks its own pre-releases
            (Some(_), None) => Ordering::Less,
            (Some(a), Some(b)) => cmp_pre(a, b),
        })
    }
}
impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

// ------------------------------------------------------------------ release JSON

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub size: u64,
}

#[derive(Debug, Clone)]
pub struct Release {
    pub tag: String,
    pub version: Version,
    pub notes: String,
    pub assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct RawAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}
#[derive(Deserialize)]
struct RawRelease {
    tag_name: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    assets: Vec<RawAsset>,
}

pub fn parse_release(json: &str) -> Result<Release, UpdateError> {
    let raw: RawRelease = serde_json::from_str(json).map_err(|e| UpdateError::Parse(e.to_string()))?;
    let version = Version::parse(&raw.tag_name).ok_or_else(|| UpdateError::Parse(t!(format!("geçersiz etiket '{}'", raw.tag_name), format!("invalid tag '{}'", raw.tag_name))))?;
    Ok(Release {
        tag: raw.tag_name,
        version,
        notes: raw.body.unwrap_or_default(),
        assets: raw.assets.into_iter().map(|a| Asset { name: a.name, url: a.browser_download_url, size: a.size }).collect(),
    })
}

/// First lines of the release notes, markdown noise removed.
pub fn summarize_notes(body: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    for line in body.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with("<!--") {
            continue;
        }
        let t = t.trim_start_matches('#').trim();
        let t = t.strip_prefix("- ").or_else(|| t.strip_prefix("* ")).map(|r| format!("• {r}")).unwrap_or_else(|| t.to_string());
        out.push(t.replace("**", "").replace('`', ""));
        if out.len() >= 8 {
            break;
        }
    }
    let mut s = out.join("\n");
    if s.chars().count() > 700 {
        s = s.chars().take(699).collect::<String>() + "…";
    }
    s
}

// ------------------------------------------------------------------ install kind

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallKind {
    Deb,
    Rpm,
    Pacman,
    AppImage(PathBuf),
    /// A binary the user owns outside system directories (e.g. `~/.local/bin`).
    Portable,
    /// Under /usr, /opt, … but owned by no package manager we know.
    SystemUnmanaged,
}

impl InstallKind {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Deb => t!(".deb paketi (dpkg/apt)", ".deb package (dpkg/apt)"),
            Self::Rpm => t!(".rpm paketi (rpm/dnf)", ".rpm package (rpm/dnf)"),
            Self::Pacman => t!("Arch paketi (pacman)", "Arch package (pacman)"),
            Self::AppImage(_) => "AppImage",
            Self::Portable => t!("Taşınabilir ikili dosya", "Portable binary"),
            Self::SystemUnmanaged => t!("Sistem dizini (paket sahibi bilinmiyor)", "System directory (package owner unknown)"),
        }
    }
}

fn is_system_path(p: &Path) -> bool {
    ["/usr", "/opt", "/bin", "/sbin", "/lib", "/lib64", "/app", "/snap"].iter().any(|d| p.starts_with(d))
}

/// `owns(cmd, args)` runs a package query and reports success. Injectable for tests.
pub fn detect_with(exe: &Path, appimage: Option<PathBuf>, owns: &dyn Fn(&str, &[&str]) -> bool) -> InstallKind {
    if let Some(a) = appimage.filter(|a| a.is_file()) {
        return InstallKind::AppImage(a);
    }
    if !is_system_path(exe) {
        return InstallKind::Portable;
    }
    let e = exe.to_string_lossy();
    let e = e.as_ref();
    if owns("dpkg", &["-S", e]) {
        InstallKind::Deb
    } else if owns("rpm", &["-qf", e]) {
        InstallKind::Rpm
    } else if owns("pacman", &["-Qo", e]) {
        InstallKind::Pacman
    } else {
        InstallKind::SystemUnmanaged
    }
}

fn run_ok(cmd: &str, args: &[&str]) -> bool {
    Command::new(cmd).args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
}

pub fn detect(exe: &Path) -> InstallKind {
    let appimage = std::env::var_os("APPIMAGE").filter(|v| !v.is_empty()).map(PathBuf::from);
    // package ownership is checked on the resolved path too (usrmerge symlinks: /bin -> /usr/bin)
    let canon = fs::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
    let kind = detect_with(exe, appimage.clone(), &run_ok);
    if kind == InstallKind::SystemUnmanaged && canon != exe {
        return detect_with(&canon, appimage, &run_ok);
    }
    kind
}

/// Path of the running executable (a replaced binary reports " (deleted)").
pub fn running_exe() -> Option<PathBuf> {
    let p = std::env::current_exe().ok()?;
    let s = p.to_string_lossy();
    Some(match s.strip_suffix(" (deleted)") {
        Some(t) => PathBuf::from(t),
        None => p,
    })
}

// ------------------------------------------------------------------ asset choice

const ARCH_FAMILIES: [&[&str]; 5] = [&["x86_64", "amd64", "x64"], &["aarch64", "arm64"], &["i386", "i686", "x86_32"], &["armv7", "armhf"], &["riscv64"]];

fn arch_family(arch: &str) -> Option<usize> {
    ARCH_FAMILIES.iter().position(|f| f.contains(&arch))
}

fn kind_suffix(kind: &InstallKind) -> Option<&'static str> {
    match kind {
        InstallKind::Deb => Some(".deb"),
        InstallKind::Rpm => Some(".rpm"),
        InstallKind::Pacman => Some(".pkg.tar.zst"),
        InstallKind::AppImage(_) => Some(".appimage"),
        InstallKind::Portable => Some(".tar.gz"),
        InstallKind::SystemUnmanaged => None,
    }
}

/// The release asset that matches how the app is installed and the CPU.
pub fn pick_asset<'a>(kind: &InstallKind, assets: &'a [Asset], arch: &str) -> Option<&'a Asset> {
    let suffix = kind_suffix(kind)?;
    let mine = arch_family(arch);
    let mut best: Option<(u8, &Asset)> = None;
    for a in assets {
        let n = a.name.to_ascii_lowercase();
        if !n.ends_with(suffix) || n.contains("src") || n.contains("source") {
            continue;
        }
        let mentioned: Vec<usize> = (0..ARCH_FAMILIES.len()).filter(|&i| ARCH_FAMILIES[i].iter().any(|t| n.contains(t))).collect();
        let score = if mentioned.is_empty() {
            1
        } else if mine.is_some_and(|m| mentioned.contains(&m)) {
            2
        } else {
            continue; // built for another CPU
        };
        if best.is_none_or(|(s, _)| score > s) {
            best = Some((score, a));
        }
    }
    best.map(|(_, a)| a)
}

/// The checksum asset covering `target`: `<name>.sha256[sum]` or a shared SHA256SUMS-style file.
pub fn find_checksum_asset<'a>(assets: &'a [Asset], target: &str) -> Option<&'a Asset> {
    let t = target.to_ascii_lowercase();
    let own = [format!("{t}.sha256"), format!("{t}.sha256sum")];
    assets
        .iter()
        .find(|a| own.contains(&a.name.to_ascii_lowercase()))
        .or_else(|| assets.iter().find(|a| ["sha256sums", "sha256sums.txt", "checksums.txt", "checksums.sha256", "sha256sum.txt"].contains(&a.name.to_ascii_lowercase().as_str())))
}

pub fn parse_checksum(text: &str, file: &str) -> Option<String> {
    let valid = |h: &str| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit());
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    for l in &lines {
        let mut it = l.split_whitespace();
        if let (Some(h), Some(name)) = (it.next(), it.next()) {
            let name = name.trim_start_matches('*').trim_start_matches("./");
            if valid(h) && name == file {
                return Some(h.to_ascii_lowercase());
            }
        }
    }
    if lines.len() == 1 {
        let h = lines[0].split_whitespace().next()?;
        if valid(h) {
            return Some(h.to_ascii_lowercase());
        }
    }
    None
}

// ------------------------------------------------------------------ network (curl)

pub fn classify_http(code: u16, body: String) -> Result<String, UpdateError> {
    match code {
        200..=299 => Ok(body),
        404 => Err(UpdateError::NotFound),
        403 | 429 => Err(UpdateError::RateLimited),
        c => Err(UpdateError::Http(c)),
    }
}

fn spawn_err(tool: &'static str, e: std::io::Error) -> UpdateError {
    if e.kind() == std::io::ErrorKind::NotFound {
        UpdateError::MissingTool(tool)
    } else {
        UpdateError::Offline(e.to_string())
    }
}

fn fetch_text(url: &str, api: bool) -> Result<String, UpdateError> {
    let mut c = Command::new("curl");
    c.args(["-sS", "-L", "--max-time", "20", "--proto", "=https", "--proto-redir", "=https", "-H", "User-Agent: atk-hub-linux-updater"]);
    if api {
        c.args(["-H", "Accept: application/vnd.github+json"]);
    }
    c.args(["-w", "\n%{http_code}", url]).stdin(Stdio::null());
    let out = c.output().map_err(|e| spawn_err("curl", e))?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    if !out.status.success() && text.trim().is_empty() {
        return Err(UpdateError::Offline(String::from_utf8_lossy(&out.stderr).lines().next().unwrap_or("").trim().to_string()));
    }
    let (body, code) = text.rsplit_once('\n').unwrap_or(("", "0"));
    classify_http(code.trim().parse().unwrap_or(0), body.to_string())
}

pub fn fetch_latest() -> Result<Release, UpdateError> {
    parse_release(&fetch_text(REPO_API, true)?)
}

fn cache_dir() -> Result<PathBuf, UpdateError> {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .ok_or_else(|| UpdateError::Install(t!("HOME tanımlı değil", "HOME is not set").into()))?;
    let d = base.join("atk-hub-linux").join("updates");
    fs::create_dir_all(&d).map_err(|e| UpdateError::Install(format!("{}: {e}", d.display())))?;
    Ok(d)
}

fn safe_file_name(n: &str) -> bool {
    !n.is_empty() && !n.starts_with('.') && Path::new(n).file_name().is_some_and(|f| f == n)
}

/// Download `url` into `dest`, reporting 0..1 progress from the growing file size.
fn download(url: &str, dest: &Path, size: u64, progress: &mut dyn FnMut(f32)) -> Result<(), UpdateError> {
    if !url.starts_with(DOWNLOAD_PREFIX) {
        return Err(UpdateError::Verify(t!(format!("beklenmeyen indirme adresi: {url}"), format!("unexpected download URL: {url}"))));
    }
    let part = dest.with_extension("part");
    let _ = fs::remove_file(&part);
    let mut child = Command::new("curl")
        .args(["-fsSL", "--proto", "=https", "--proto-redir", "=https", "--max-time", "900", "-H", "User-Agent: atk-hub-linux-updater", "-o"])
        .arg(&part)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| spawn_err("curl", e))?;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) => {
                if size > 0 {
                    let got = fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
                    progress((got as f32 / size as f32).min(0.99));
                }
                std::thread::sleep(Duration::from_millis(150));
            }
            Err(e) => return Err(UpdateError::Offline(e.to_string())),
        }
    };
    if !status.success() {
        let mut err = String::new();
        if let Some(mut s) = child.stderr.take() {
            let _ = s.read_to_string(&mut err);
        }
        let _ = fs::remove_file(&part);
        return Err(UpdateError::Offline(err.lines().next().unwrap_or(t!("indirme başarısız", "download failed")).trim().to_string()));
    }
    fs::rename(&part, dest).map_err(|e| UpdateError::Install(format!("{}: {e}", dest.display())))?;
    progress(1.0);
    Ok(())
}

pub fn sha256_of(path: &Path) -> Result<String, UpdateError> {
    let out = Command::new("sha256sum").arg(path).output().map_err(|e| spawn_err("sha256sum", e))?;
    if !out.status.success() {
        return Err(UpdateError::Verify(t!("sha256sum çalışmadı", "sha256sum did not run").into()));
    }
    String::from_utf8_lossy(&out.stdout).split_whitespace().next().map(|h| h.to_ascii_lowercase()).ok_or_else(|| UpdateError::Verify(t!("sha256sum çıktısı boş", "sha256sum output is empty").into()))
}

// ------------------------------------------------------------------ install

/// The privileged install command for a package kind (pure; `have` tells which tools exist).
pub fn package_command(kind: &InstallKind, file: &Path, have: &dyn Fn(&str) -> bool) -> Option<Vec<String>> {
    let f = file.to_string_lossy().into_owned();
    let v = |parts: &[&str]| parts.iter().map(|s| s.to_string()).chain(std::iter::once(f.clone())).collect::<Vec<_>>();
    match kind {
        InstallKind::Deb if have("apt") => Some(v(&["pkexec", "apt", "install", "-y"])),
        InstallKind::Deb => Some(v(&["pkexec", "dpkg", "-i"])),
        InstallKind::Rpm if have("dnf") => Some(v(&["pkexec", "dnf", "install", "-y"])),
        InstallKind::Rpm => Some(v(&["pkexec", "rpm", "-Uvh"])),
        InstallKind::Pacman => Some(v(&["pkexec", "pacman", "-U", "--noconfirm"])),
        _ => None,
    }
}

fn on_path(tool: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(tool).is_file()))
}

fn run_package_install(kind: &InstallKind, file: &Path) -> Result<(), UpdateError> {
    let argv = package_command(kind, file, &on_path).ok_or_else(|| UpdateError::Install(t!("bu kurulum türü için paket komutu yok", "no package command for this install type").into()))?;
    if !on_path("pkexec") {
        return Err(UpdateError::MissingTool("pkexec"));
    }
    let out = Command::new(&argv[0]).args(&argv[1..]).stdin(Stdio::null()).output().map_err(|e| spawn_err("pkexec", e))?;
    if out.status.success() {
        return Ok(());
    }
    if matches!(out.status.code(), Some(126)) {
        return Err(UpdateError::Cancelled);
    }
    let text = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    let tail: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let tail = tail[tail.len().saturating_sub(3)..].join(" | ");
    Err(UpdateError::Install(if tail.is_empty() { t!(format!("çıkış kodu {:?}", out.status.code()), format!("exit code {:?}", out.status.code())) } else { tail }))
}

fn is_elf(p: &Path) -> bool {
    let mut b = [0u8; 4];
    fs::File::open(p).and_then(|mut f| f.read_exact(&mut b)).is_ok() && b == *b"\x7fELF"
}

fn find_binary(dir: &Path, depth: u32) -> Option<PathBuf> {
    for e in fs::read_dir(dir).ok()?.flatten() {
        let p = e.path();
        let ft = e.file_type().ok()?;
        if ft.is_file() && BIN_NAMES.iter().any(|n| e.file_name() == *n) && is_elf(&p) {
            return Some(p);
        }
        if ft.is_dir() && depth > 0 {
            if let Some(f) = find_binary(&p, depth - 1) {
                return Some(f);
            }
        }
    }
    None
}

/// Unpack a release tarball into a fresh directory and return the executable inside.
pub fn extract_binary(archive: &Path, work: &Path) -> Result<PathBuf, UpdateError> {
    let _ = fs::remove_dir_all(work);
    fs::create_dir_all(work).map_err(|e| UpdateError::Install(format!("{}: {e}", work.display())))?;
    let st = Command::new("tar")
        .args(["-xzf"])
        .arg(archive)
        .arg("-C")
        .arg(work)
        .arg("--no-same-owner")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| spawn_err("tar", e))?;
    if !st.success() {
        return Err(UpdateError::Install(t!("arşiv açılamadı", "could not extract the archive").into()));
    }
    find_binary(work, 3).ok_or_else(|| UpdateError::Install(t!("arşivde çalıştırılabilir dosya bulunamadı", "no executable found in the archive").into()))
}

/// Atomically replace `target` with `new`: copy beside it, `chmod +x`, `rename`.
/// A running binary can be renamed over on Linux; it keeps running from the old inode.
pub fn replace_file(new: &Path, target: &Path) -> Result<(), UpdateError> {
    use std::os::unix::fs::PermissionsExt;
    let dir = target.parent().ok_or_else(|| UpdateError::Install(t!("hedef dizini yok", "no target directory").into()))?;
    let tmp = dir.join(format!(".{}.new.{}", target.file_name().and_then(|n| n.to_str()).unwrap_or("atk-hub-linux"), std::process::id()));
    let io = |e: std::io::Error| UpdateError::Install(format!("{}: {e}", dir.display()));
    let res = (|| {
        fs::copy(new, &tmp)?;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755))?;
        fs::File::open(&tmp)?.sync_all()?;
        fs::rename(&tmp, target)
    })();
    if let Err(e) = res {
        let _ = fs::remove_file(&tmp);
        return Err(io(e));
    }
    Ok(())
}

// ------------------------------------------------------------------ orchestration

/// Result of a check, everything the UI needs to show and the installer needs to act.
#[derive(Debug, Clone)]
pub struct CheckResult {
    pub current: Version,
    pub latest: Version,
    pub tag: String,
    pub newer: bool,
    pub notes: String,
    pub kind: InstallKind,
    pub asset: Option<Asset>,
    pub checksum: Option<Asset>,
    /// What to do by hand when the updater cannot install on its own.
    pub manual_hint: Option<String>,
}

impl CheckResult {
    pub fn can_install(&self) -> bool {
        self.newer && self.asset.is_some()
    }
}

pub fn assess(current: &str, release: Release, kind: InstallKind, arch: &str) -> Result<CheckResult, UpdateError> {
    let current = Version::parse(current).ok_or_else(|| UpdateError::Parse(t!(format!("kendi sürümüm geçersiz: {current}"), format!("own version is invalid: {current}"))))?;
    let asset = pick_asset(&kind, &release.assets, arch).cloned();
    let checksum = asset.as_ref().and_then(|a| find_checksum_asset(&release.assets, &a.name).cloned());
    let manual_hint = match (&kind, &asset) {
        (InstallKind::SystemUnmanaged, _) => Some(t!(format!("Bu kopya hiçbir paket yöneticisine ait değil; elle güncelleyin: {RELEASES_PAGE}"), format!("This copy is not owned by any package manager; update it manually: {RELEASES_PAGE}"))),
        (InstallKind::Pacman, None) => Some(t!("Arch: sürümde .pkg.tar.zst yok. Depo/AUR paketinizi güncelleyin, örn. `yay -Syu atk-hub-linux` (ya da `sudo pacman -Syu`)", "Arch: the release has no .pkg.tar.zst. Update your repo/AUR package, e.g. `yay -Syu atk-hub-linux` (or `sudo pacman -Syu`)").into()),
        (_, None) => Some(t!(format!("Sürümde bu kurulum türüne uygun dosya yok: {RELEASES_PAGE}"), format!("The release has no file for this install type: {RELEASES_PAGE}"))),
        _ => None,
    };
    Ok(CheckResult {
        newer: release.version > current,
        latest: release.version,
        current,
        tag: release.tag,
        notes: summarize_notes(&release.notes),
        kind,
        asset,
        checksum,
        manual_hint,
    })
}

/// Network + detection. Run on a worker thread.
pub fn check(current: &str, exe: &Path) -> Result<CheckResult, UpdateError> {
    let release = fetch_latest()?;
    assess(current, release, detect(exe), std::env::consts::ARCH)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Downloading,
    Verifying,
    Installing,
}

/// What the install did (the new version is used after a restart).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Applied {
    pub summary: String,
}

/// Download, verify and install. Run on a worker thread.
pub fn apply(plan: &CheckResult, exe: &Path, progress: &mut dyn FnMut(Stage, f32)) -> Result<Applied, UpdateError> {
    let asset = plan.asset.as_ref().ok_or_else(|| UpdateError::Install(t!("uygun dosya yok", "no suitable file").into()))?;
    if !safe_file_name(&asset.name) {
        return Err(UpdateError::Verify(t!(format!("güvensiz dosya adı: {}", asset.name), format!("unsafe file name: {}", asset.name))));
    }
    let dir = cache_dir()?;
    let file = dir.join(&asset.name);
    progress(Stage::Downloading, 0.0);
    download(&asset.url, &file, asset.size, &mut |p| progress(Stage::Downloading, p))?;

    progress(Stage::Verifying, 1.0);
    if let Some(c) = &plan.checksum {
        let want = parse_checksum(&fetch_text(&c.url, false)?, &asset.name).ok_or_else(|| UpdateError::Verify(t!("sağlama dosyası okunamadı", "could not read the checksum file").into()))?;
        let got = sha256_of(&file)?;
        if got != want {
            let _ = fs::remove_file(&file);
            return Err(UpdateError::Verify(t!(format!("SHA-256 uyuşmuyor (beklenen {}…, gelen {}…)", &want[..12], &got[..12]), format!("SHA-256 mismatch (expected {}…, got {}…)", &want[..12], &got[..12]))));
        }
    }
    let verified = if plan.checksum.is_some() { t!("SHA-256 doğrulandı", "SHA-256 verified") } else { t!("sağlama dosyası yok, doğrulanmadı", "no checksum file, not verified") };

    progress(Stage::Installing, 1.0);
    let summary = match &plan.kind {
        InstallKind::Deb | InstallKind::Rpm | InstallKind::Pacman => {
            run_package_install(&plan.kind, &file)?;
            t!(format!("{} kuruldu ({verified})", plan.tag), format!("{} installed ({verified})", plan.tag))
        }
        InstallKind::AppImage(target) => {
            if !is_elf(&file) {
                return Err(UpdateError::Verify(t!("AppImage geçerli bir ELF dosyası değil", "the AppImage is not a valid ELF file").into()));
            }
            replace_file(&file, target)?;
            t!(format!("AppImage {} sürümüne güncellendi ({verified})", plan.tag), format!("AppImage updated to {} ({verified})", plan.tag))
        }
        InstallKind::Portable => {
            let bin = extract_binary(&file, &dir.join(format!("extract-{}", std::process::id())))?;
            replace_file(&bin, exe)?;
            let _ = fs::remove_dir_all(dir.join(format!("extract-{}", std::process::id())));
            t!(format!("{} sürümüne güncellendi: {} ({verified})", plan.tag, exe.display()), format!("Updated to {}: {} ({verified})", plan.tag, exe.display()))
        }
        InstallKind::SystemUnmanaged => return Err(UpdateError::Install(t!("paket yöneticisi olmadan sistem dosyası değiştirilmez", "system files are not modified without a package manager").into())),
    };
    let _ = fs::remove_file(&file);
    Ok(Applied { summary })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }
    fn asset(n: &str) -> Asset {
        Asset { name: n.into(), url: format!("{DOWNLOAD_PREFIX}v1/{n}"), size: 10 }
    }
    fn tmpdir(n: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("atk-upd-{n}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn semver_ordering() {
        assert!(v("v0.1.1") > v("0.1.0"));
        assert!(v("0.10.0") > v("0.9.9")); // numeric, not lexical
        assert!(v("1.0.0") > v("1.0.0-rc.1"));
        assert!(v("1.0.0-rc.2") > v("1.0.0-rc.1"));
        assert!(v("1.0.0-rc.10") > v("1.0.0-rc.9"));
        assert!(v("1.0.0-alpha") < v("1.0.0-alpha.1"));
        assert_eq!(v("1.2.3+build5"), v("1.2.3"));
        assert_eq!(v("v2.0"), v("2.0.0"));
        for bad in ["", "v", "a.b.c", "1.2.3.4", "1..2", "1.2.3-"] {
            assert!(Version::parse(bad).is_none(), "{bad}");
        }
        assert_eq!(v("1.2.3-rc.1").to_string(), "1.2.3-rc.1");
    }

    #[test]
    fn release_json_parses_and_tolerates_missing_fields() {
        let j = r#"{"tag_name":"v0.2.0","body":null,"assets":[{"name":"a.deb","browser_download_url":"https://github.com/x","size":5,"extra":1}]}"#;
        let r = parse_release(j).unwrap();
        assert_eq!(r.version, v("0.2.0"));
        assert_eq!(r.assets[0].size, 5);
        assert!(matches!(parse_release("{}"), Err(UpdateError::Parse(_))));
        assert!(matches!(parse_release("<html>"), Err(UpdateError::Parse(_))));
        assert!(matches!(parse_release(r#"{"tag_name":"nightly"}"#), Err(UpdateError::Parse(_))));
    }

    #[test]
    fn http_status_classification() {
        assert_eq!(classify_http(200, "x".into()), Ok("x".into()));
        assert_eq!(classify_http(404, String::new()), Err(UpdateError::NotFound));
        assert_eq!(classify_http(403, String::new()), Err(UpdateError::RateLimited));
        assert_eq!(classify_http(429, String::new()), Err(UpdateError::RateLimited));
        assert_eq!(classify_http(500, String::new()), Err(UpdateError::Http(500)));
        assert_eq!(classify_http(0, String::new()), Err(UpdateError::Http(0)));
    }

    #[test]
    fn notes_summary_is_short_and_plain() {
        let s = summarize_notes("## Yenilikler\n\n- **Hızlı** başlangıç\n* `tray` düzeltmesi\n<!-- x -->\nson");
        assert_eq!(s, "Yenilikler\n• Hızlı başlangıç\n• tray düzeltmesi\nson");
        let long = "a".repeat(2000);
        assert!(summarize_notes(&long).chars().count() <= 700);
        assert_eq!(summarize_notes(""), "");
    }

    #[test]
    fn detection_order_and_paths() {
        let none = |_: &str, _: &[&str]| false;
        let only = |who: &'static str| move |c: &str, _: &[&str]| c == who;
        let exe = Path::new("/usr/bin/atk-hub-linux");
        assert_eq!(detect_with(exe, None, &only("dpkg")), InstallKind::Deb);
        assert_eq!(detect_with(exe, None, &only("rpm")), InstallKind::Rpm);
        assert_eq!(detect_with(exe, None, &only("pacman")), InstallKind::Pacman);
        assert_eq!(detect_with(exe, None, &none), InstallKind::SystemUnmanaged);
        // user-owned location: package managers are not even asked
        let panics = |_: &str, _: &[&str]| -> bool { panic!("must not query") };
        assert_eq!(detect_with(Path::new("/home/u/.local/bin/atk-hub-linux"), None, &panics), InstallKind::Portable);
        // AppImage wins when the file exists
        let d = tmpdir("ai");
        let ai = d.join("App.AppImage");
        fs::write(&ai, b"x").unwrap();
        assert_eq!(detect_with(exe, Some(ai.clone()), &panics), InstallKind::AppImage(ai));
        assert_eq!(detect_with(Path::new("/home/u/x"), Some(d.join("gone")), &none), InstallKind::Portable);
        let _ = fs::remove_dir_all(d);
    }

    #[test]
    fn asset_selection_matches_kind_and_arch() {
        let assets: Vec<Asset> = [
            "atk-hub-linux_0.2.0_arm64.deb",
            "atk-hub-linux_0.2.0_amd64.deb",
            "atk-hub-linux-0.2.0-1.x86_64.rpm",
            "atk-hub-linux-0.2.0-x86_64.pkg.tar.zst",
            "atk-hub-linux-0.2.0-linux-x86_64.tar.gz",
            "atk-hub-linux-0.2.0-src.tar.gz",
            "atk-hub-linux-x86_64.AppImage",
            "SHA256SUMS",
        ]
        .iter()
        .map(|n| asset(n))
        .collect();
        let pick = |k: &InstallKind, arch: &str| pick_asset(k, &assets, arch).map(|a| a.name.clone());
        assert_eq!(pick(&InstallKind::Deb, "x86_64").as_deref(), Some("atk-hub-linux_0.2.0_amd64.deb"));
        assert_eq!(pick(&InstallKind::Deb, "aarch64").as_deref(), Some("atk-hub-linux_0.2.0_arm64.deb"));
        assert_eq!(pick(&InstallKind::Rpm, "x86_64").as_deref(), Some("atk-hub-linux-0.2.0-1.x86_64.rpm"));
        assert_eq!(pick(&InstallKind::Rpm, "aarch64"), None);
        assert_eq!(pick(&InstallKind::Pacman, "x86_64").as_deref(), Some("atk-hub-linux-0.2.0-x86_64.pkg.tar.zst"));
        assert_eq!(pick(&InstallKind::Portable, "x86_64").as_deref(), Some("atk-hub-linux-0.2.0-linux-x86_64.tar.gz"), "source tarball is skipped");
        assert_eq!(pick(&InstallKind::AppImage(PathBuf::new()), "x86_64").as_deref(), Some("atk-hub-linux-x86_64.AppImage"));
        assert_eq!(pick(&InstallKind::SystemUnmanaged, "x86_64"), None);
        // an arch-less name is acceptable, an arch-specific match is preferred
        let a2 = [asset("tool.deb"), asset("tool_amd64.deb")];
        assert_eq!(pick_asset(&InstallKind::Deb, &a2, "x86_64").unwrap().name, "tool_amd64.deb");
        assert_eq!(pick_asset(&InstallKind::Deb, &a2[..1], "x86_64").unwrap().name, "tool.deb");
    }

    #[test]
    fn checksum_lookup_and_parsing() {
        let h = "a".repeat(64);
        let assets = [asset("p.tar.gz"), asset("p.tar.gz.sha256"), asset("SHA256SUMS")];
        assert_eq!(find_checksum_asset(&assets, "p.tar.gz").unwrap().name, "p.tar.gz.sha256");
        assert_eq!(find_checksum_asset(&assets[..1], "p.tar.gz"), None);
        assert_eq!(find_checksum_asset(&[asset("SHA256SUMS")], "x").unwrap().name, "SHA256SUMS");
        assert_eq!(parse_checksum(&format!("{h}\n"), "p.tar.gz"), Some(h.clone()));
        assert_eq!(parse_checksum(&format!("{h}  p.tar.gz\n{}  other\n", "b".repeat(64)), "p.tar.gz"), Some(h.clone()));
        assert_eq!(parse_checksum(&format!("{}  other\n{h} *p.tar.gz", "b".repeat(64)), "p.tar.gz"), Some(h.clone()));
        assert_eq!(parse_checksum(&format!("{}  other\n{}  other2", h, h), "p.tar.gz"), None);
        assert_eq!(parse_checksum("zzz", "p"), None);
    }

    #[test]
    fn package_commands_use_pkexec_and_the_right_manager() {
        let f = Path::new("/c/x.deb");
        let all = |_: &str| true;
        let none = |_: &str| false;
        assert_eq!(package_command(&InstallKind::Deb, f, &all).unwrap(), ["pkexec", "apt", "install", "-y", "/c/x.deb"]);
        assert_eq!(package_command(&InstallKind::Deb, f, &none).unwrap(), ["pkexec", "dpkg", "-i", "/c/x.deb"]);
        assert_eq!(package_command(&InstallKind::Rpm, f, &all).unwrap()[..4], ["pkexec", "dnf", "install", "-y"]);
        assert_eq!(package_command(&InstallKind::Rpm, f, &none).unwrap()[..3], ["pkexec", "rpm", "-Uvh"]);
        assert_eq!(package_command(&InstallKind::Pacman, f, &all).unwrap()[..4], ["pkexec", "pacman", "-U", "--noconfirm"]);
        assert!(package_command(&InstallKind::Portable, f, &all).is_none());
        assert!(package_command(&InstallKind::SystemUnmanaged, f, &all).is_none());
    }

    #[test]
    fn assess_flags_newer_and_manual_hints() {
        let rel = |tag: &str, assets: Vec<Asset>| Release { tag: tag.into(), version: v(tag), notes: "- a".into(), assets };
        let r = assess("0.1.0", rel("v0.1.1", vec![asset("a_amd64.deb")]), InstallKind::Deb, "x86_64").unwrap();
        assert!(r.newer && r.can_install() && r.manual_hint.is_none());
        let r = assess("0.1.1", rel("v0.1.1", vec![asset("a_amd64.deb")]), InstallKind::Deb, "x86_64").unwrap();
        assert!(!r.newer && !r.can_install());
        let r = assess("0.2.0", rel("v0.1.9", vec![]), InstallKind::Portable, "x86_64").unwrap();
        assert!(!r.newer, "never offer a downgrade");
        let r = assess("0.1.0", rel("v0.2.0", vec![]), InstallKind::Pacman, "x86_64").unwrap();
        assert!(r.newer && !r.can_install() && r.manual_hint.unwrap().contains("yay"));
        let r = assess("0.1.0", rel("v0.2.0", vec![asset("a_amd64.deb")]), InstallKind::SystemUnmanaged, "x86_64").unwrap();
        assert!(!r.can_install() && r.manual_hint.is_some());
        assert!(assess("junk", rel("v0.2.0", vec![]), InstallKind::Portable, "x86_64").is_err());
    }

    #[test]
    fn download_rejects_foreign_urls_and_unsafe_names() {
        let d = tmpdir("dl");
        let e = download("https://evil.example/x.deb", &d.join("x.deb"), 1, &mut |_| {}).unwrap_err();
        assert!(matches!(e, UpdateError::Verify(_)));
        assert!(!safe_file_name("../x") && !safe_file_name(".hidden") && !safe_file_name("a/b") && !safe_file_name(""));
        assert!(safe_file_name("atk-hub-linux_0.2.0_amd64.deb"));
        let _ = fs::remove_dir_all(d);
    }

    #[test]
    fn tarball_extract_and_atomic_replace() {
        use std::os::unix::fs::PermissionsExt;
        let d = tmpdir("tar");
        // build a tarball holding an ELF-looking file in a subdirectory
        let src = d.join("src/pkg");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("atk-hub-linux"), b"\x7fELFnew-binary").unwrap();
        let tgz = d.join("rel.tar.gz");
        let st = Command::new("tar").arg("-czf").arg(&tgz).arg("-C").arg(d.join("src")).arg("pkg").status().unwrap();
        assert!(st.success());
        let bin = extract_binary(&tgz, &d.join("work")).unwrap();
        // replace a "running" target: old content swapped atomically, mode executable, no temp left
        let bindir = d.join("bin");
        fs::create_dir_all(&bindir).unwrap();
        let target = bindir.join("atk-hub-linux");
        fs::write(&target, b"old").unwrap();
        replace_file(&bin, &target).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"\x7fELFnew-binary");
        assert_eq!(fs::metadata(&target).unwrap().permissions().mode() & 0o777, 0o755);
        assert_eq!(fs::read_dir(&bindir).unwrap().count(), 1);
        // an archive without the binary is an error, not a panic
        fs::write(src.join("atk-hub-linux"), b"notelf").unwrap();
        let tgz2 = d.join("bad.tar.gz");
        assert!(Command::new("tar").arg("-czf").arg(&tgz2).arg("-C").arg(d.join("src")).arg("pkg").status().unwrap().success());
        assert!(extract_binary(&tgz2, &d.join("work2")).is_err());
        // unwritable destination directory reports an error and leaves nothing behind
        assert!(replace_file(&bin, Path::new("/proc/atk-hub-linux")).is_err());
        let _ = fs::remove_dir_all(d);
    }

    #[test]
    fn sha256_matches_known_vector() {
        let d = tmpdir("sha");
        let f = d.join("abc");
        fs::write(&f, b"abc").unwrap();
        assert_eq!(sha256_of(&f).unwrap(), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        let _ = fs::remove_dir_all(d);
    }
}
