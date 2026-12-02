//! GitHub release checker and self-updater using native Windows WinHTTP.
//!
//! Queries `https://api.github.com/repos/dofastted/rtm/releases/latest`, compares semantic
//! versions against `CARGO_PKG_VERSION`, streams the architecture-matching Inno Setup installer
//! with progress & cancellation, verifies SHA-256 against `SHA256SUMS.txt` when present, and
//! launches the installer.

use crate::sys::util::{err_msg, pcwstr, wide};
use serde::Deserialize;
use std::ffi::c_void;
use std::fs::{self, File};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
    WINHTTP_ADDREQ_FLAG_ADD, WINHTTP_ADDREQ_FLAG_REPLACE, WINHTTP_FLAG_SECURE,
    WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
    WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
    WinHttpSetTimeouts,
};
use windows::core::PCWSTR;

const REPO_LATEST_API: &str = "https://api.github.com/repos/dofastted/rtm/releases/latest";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseInfo {
    pub version: String,
    pub tag: String,
    pub html_url: String,
    pub notes: String,
    pub asset_name: String,
    pub download_url: String,
    pub asset_size: u64,
    pub checksums_url: Option<String>,
}

#[derive(Clone, Debug)]
pub enum CheckOutcome {
    UpToDate { latest: String },
    Available(ReleaseInfo),
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

/// Current target architecture suffix used in release installer asset names.
fn current_arch_tag() -> &'static str {
    #[cfg(target_arch = "aarch64")]
    {
        "windows-arm64"
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        "windows-x64"
    }
}

/// Parse `v0.5.1` or `0.5.1-rc1` into `(major, minor, patch, is_prerelease)`.
pub fn parse_semver(raw: &str) -> Option<(u32, u32, u32, bool)> {
    let s = raw.trim().trim_start_matches(['v', 'V']);
    let (core, pre) = match s.split_once('-') {
        Some((c, p)) => (c, !p.is_empty()),
        None => (s, false),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u32>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u32>().ok()?;
    Some((major, minor, patch, pre))
}

/// True when `candidate` is strictly newer than `current`.
pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    let (Some((cmaj, cmin, cpat, cpre)), Some((nmaj, nmin, npat, npre))) =
        (parse_semver(current), parse_semver(candidate))
    else {
        return false;
    };
    match (nmaj, nmin, npat).cmp(&(cmaj, cmin, cpat)) {
        std::cmp::Ordering::Greater => true,
        std::cmp::Ordering::Less => false,
        // Stable release beats prerelease of the same core version.
        std::cmp::Ordering::Equal => cpre && !npre,
    }
}

/// Parse an `https://host[:port]/path` URL into `(host, port, path_and_query)`.
fn parse_https_url(url: &str) -> Result<(String, u16, String), String> {
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| "Only HTTPS URLs are supported.".to_string())?;
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (
            h.to_string(),
            p.parse::<u16>()
                .map_err(|_| "Invalid URL port.".to_string())?,
        ),
        None => (authority.to_string(), 443u16),
    };
    if host.is_empty() {
        return Err("Empty URL host.".to_string());
    }
    Ok((host, port, path.to_string()))
}

struct WinHttpHandle(*mut c_void);

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

fn winhttp_get(
    url: &str,
    accept: &str,
    cancel: Option<&AtomicBool>,
    mut on_chunk: impl FnMut(&[u8], u64, u64) -> Result<(), String>,
) -> Result<(), String> {
    let (host, port, path) = parse_https_url(url)?;
    let agent = wide(&format!("RustTaskManager/{}", env!("CARGO_PKG_VERSION")));
    let host_w = wide(&host);
    let verb_w = wide("GET");
    let path_w = wide(&path);
    let headers_w: Vec<u16> = format!("Accept: {accept}\r\nX-GitHub-Api-Version: 2022-11-28\r\n")
        .encode_utf16()
        .collect();

    unsafe {
        let mut session = WinHttpOpen(
            pcwstr(&agent),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if session.is_null() {
            // Fall back to default proxy mode on older Windows / restricted WinHTTP setups where
            // WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY is unavailable.
            session = WinHttpOpen(
                pcwstr(&agent),
                WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            );
        }
        if session.is_null() {
            return Err(err_msg(&windows::core::Error::from_thread()));
        }
        let session = WinHttpHandle(session);
        let _ = WinHttpSetTimeouts(session.0, 10_000, 10_000, 15_000, 30_000);

        let connect = WinHttpConnect(session.0, pcwstr(&host_w), port, 0);
        if connect.is_null() {
            return Err(err_msg(&windows::core::Error::from_thread()));
        }
        let connect = WinHttpHandle(connect);

        let req = WinHttpOpenRequest(
            connect.0,
            pcwstr(&verb_w),
            pcwstr(&path_w),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        );
        if req.is_null() {
            return Err(err_msg(&windows::core::Error::from_thread()));
        }
        let req = WinHttpHandle(req);

        let _ = WinHttpAddRequestHeaders(
            req.0,
            &headers_w,
            WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
        );

        WinHttpSendRequest(req.0, None, None, 0, 0, 0).map_err(|e| err_msg(&e))?;
        WinHttpReceiveResponse(req.0, std::ptr::null_mut()).map_err(|e| err_msg(&e))?;

        let mut status = 0u32;
        let mut status_len = std::mem::size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut u32 as *mut c_void),
            &mut status_len,
            std::ptr::null_mut(),
        )
        .map_err(|e| err_msg(&e))?;
        if !(200..300).contains(&status) {
            return Err(format!("HTTP {status}"));
        }

        let mut len_buf = [0u16; 32];
        let mut len_bytes = (len_buf.len() * 2) as u32;
        let total = if WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_CONTENT_LENGTH,
            PCWSTR::null(),
            Some(len_buf.as_mut_ptr() as *mut c_void),
            &mut len_bytes,
            std::ptr::null_mut(),
        )
        .is_ok()
        {
            let count = (len_bytes as usize / 2).min(len_buf.len());
            String::from_utf16_lossy(&len_buf[..count])
                .trim()
                .parse::<u64>()
                .unwrap_or(0)
        } else {
            0
        };

        let mut buf = [0u8; 32 * 1024];
        let mut downloaded = 0u64;
        loop {
            if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                return Err("cancelled".to_string());
            }
            let mut read = 0u32;
            WinHttpReadData(
                req.0,
                buf.as_mut_ptr() as *mut c_void,
                buf.len() as u32,
                &mut read,
            )
            .map_err(|e| err_msg(&e))?;
            if read == 0 {
                break;
            }
            downloaded += read as u64;
            on_chunk(&buf[..read as usize], downloaded, total)?;
        }
    }
    Ok(())
}

fn fetch_text(url: &str, accept: &str, max_bytes: usize) -> Result<String, String> {
    let mut bytes = Vec::new();
    winhttp_get(url, accept, None, |chunk, _, _| {
        if bytes.len() + chunk.len() > max_bytes {
            return Err("Response exceeded size limit.".to_string());
        }
        bytes.extend_from_slice(chunk);
        Ok(())
    })?;
    String::from_utf8(bytes).map_err(|e| e.to_string())
}

/// Check GitHub's latest release for a newer version of Rust Task Manager.
pub fn check_latest() -> Result<CheckOutcome, String> {
    let body = fetch_text(REPO_LATEST_API, "application/vnd.github+json", 512 * 1024)?;
    let rel: GhRelease =
        serde_json::from_str(&body).map_err(|e| format!("Invalid GitHub response: {e}"))?;
    let current = env!("CARGO_PKG_VERSION");
    let latest_ver = rel.tag_name.trim_start_matches(['v', 'V']).to_string();
    if !is_newer_version(current, &rel.tag_name) {
        return Ok(CheckOutcome::UpToDate { latest: latest_ver });
    }

    let arch = current_arch_tag();
    let setup_suffix = format!("{arch}-setup.exe");
    let asset = rel
        .assets
        .iter()
        .find(|a| a.name.to_ascii_lowercase().ends_with(&setup_suffix))
        .ok_or_else(|| {
            format!(
                "Release {} does not contain a {setup_suffix} installer yet.",
                rel.tag_name
            )
        })?;
    let checksums_url = rel
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("SHA256SUMS.txt"))
        .map(|a| a.browser_download_url.clone());

    Ok(CheckOutcome::Available(ReleaseInfo {
        version: latest_ver,
        tag: rel.tag_name,
        html_url: rel.html_url,
        notes: rel.body.trim().to_string(),
        asset_name: asset.name.clone(),
        download_url: asset.browser_download_url.clone(),
        asset_size: asset.size,
        checksums_url,
    }))
}

/// Look up the expected lowercase hex SHA-256 for `filename` in a `SHA256SUMS.txt` file.
pub fn find_expected_sha256(sums_text: &str, filename: &str) -> Option<String> {
    for line in sums_text.lines() {
        let mut parts = line.split_whitespace();
        let hash = parts.next()?;
        let name = parts.next()?;
        if name.eq_ignore_ascii_case(filename)
            && hash.len() == 64
            && hash.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

/// Download the release installer to `%TEMP%\RustTaskManager-update`, verify its SHA-256 against
/// `SHA256SUMS.txt` when available, and return the final installer path.
pub fn download_installer(
    info: &ReleaseInfo,
    cancel: Arc<AtomicBool>,
    mut on_progress: impl FnMut(u64, u64),
) -> Result<PathBuf, String> {
    let dir = std::env::temp_dir().join("RustTaskManager-update");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let final_path = dir.join(&info.asset_name);
    let part_path = dir.join(format!("{}.part", info.asset_name));
    let _ = fs::remove_file(&part_path);

    let mut file = File::create(&part_path).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let expected_size = info.asset_size;

    let res = winhttp_get(
        &info.download_url,
        "application/octet-stream",
        Some(&cancel),
        |chunk, downloaded, header_total| {
            file.write_all(chunk).map_err(|e| e.to_string())?;
            hasher.update(chunk);
            let total = if header_total > 0 {
                header_total
            } else {
                expected_size
            };
            on_progress(downloaded, total);
            Ok(())
        },
    );
    drop(file);
    if let Err(e) = res {
        let _ = fs::remove_file(&part_path);
        return Err(e);
    }

    let actual_hex = hasher.finalize_hex();
    if let Some(sums_url) = &info.checksums_url
        && let Ok(sums_txt) = fetch_text(sums_url, "text/plain", 64 * 1024)
        && let Some(expected_hex) = find_expected_sha256(&sums_txt, &info.asset_name)
        && actual_hex != expected_hex
    {
        let _ = fs::remove_file(&part_path);
        return Err(format!(
            "SHA-256 verification failed (expected {expected_hex}, got {actual_hex})."
        ));
    }

    let _ = fs::remove_file(&final_path);
    fs::rename(&part_path, &final_path).map_err(|e| e.to_string())?;
    Ok(final_path)
}

// ---------------------------------------------------------------------------------------------
// Minimal pure-Rust SHA-256 (FIPS 180-4) for verifying downloaded release installers
// ---------------------------------------------------------------------------------------------

struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Sha256 {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (dst, chunk) in w[..16].iter_mut().zip(block.as_chunks::<4>().0) {
            *dst = u32::from_be_bytes(*chunk);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for (&k, &wi) in Self::K.iter().zip(w.iter()) {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(k)
                .wrapping_add(wi);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_len += data.len() as u64;
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                Self::compress(&mut self.state, &self.buf);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let block: &[u8; 64] = data[..64].try_into().unwrap();
            Self::compress(&mut self.state, block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn finalize_hex(mut self) -> String {
        let bit_len = self.total_len.wrapping_mul(8);
        self.update(&[0x80]);
        if self.buf_len > 56 {
            let pad = [0u8; 64];
            self.update(&pad[..64 - self.buf_len]);
        }
        let zeros = 56 - self.buf_len;
        let pad = [0u8; 56];
        self.update(&pad[..zeros]);
        self.update(&bit_len.to_be_bytes());
        let mut out = String::with_capacity(64);
        for word in self.state {
            out.push_str(&format!("{word:08x}"));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_semver_versions_correctly() {
        assert!(is_newer_version("0.5.1", "v0.5.2"));
        assert!(is_newer_version("0.5.1", "v0.6.0"));
        assert!(is_newer_version("0.5.1", "1.0.0"));
        assert!(!is_newer_version("0.5.1", "v0.5.1"));
        assert!(!is_newer_version("0.5.1", "v0.5.0"));
        assert!(is_newer_version("0.6.0-rc1", "v0.6.0"));
        assert!(!is_newer_version("0.6.0", "v0.6.0-rc1"));
    }

    #[test]
    fn parses_https_urls() {
        let (h, p, path) =
            parse_https_url("https://api.github.com/repos/dofastted/rtm/releases/latest").unwrap();
        assert_eq!(h, "api.github.com");
        assert_eq!(p, 443);
        assert_eq!(path, "/repos/dofastted/rtm/releases/latest");
        assert!(parse_https_url("http://example.com/a").is_err());
    }

    #[test]
    fn extracts_sha256_from_checksums_file() {
        let sums = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  rtm-0.5.1-windows-x64-setup.exe\n";
        assert_eq!(
            find_expected_sha256(sums, "rtm-0.5.1-windows-x64-setup.exe").as_deref(),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
        assert!(find_expected_sha256(sums, "other.exe").is_none());
    }

    #[test]
    fn sha256_matches_nist_vector() {
        let mut h = Sha256::new();
        h.update(b"abc");
        assert_eq!(
            h.finalize_hex(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
