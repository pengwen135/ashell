//! Finder exports one public.file-url per item. Only a fresh user Copy in
//! the attached sheet may replace the pasteboard. Never clear it on Drop.
use super::{
    worker::{Result, CHANGED, FAILED},
    Directions,
};
use std::{collections::HashSet, path::PathBuf, time::Instant};

#[cfg(target_os = "macos")]
mod appkit;
#[cfg(target_os = "macos")]
pub(in crate::service::rdp) use appkit::wait_ready;
#[cfg(target_os = "macos")]
pub(super) use appkit::{directions, install, open, ordinary};
#[cfg(test)]
#[path = "../tests/file_clipboard/macos.rs"]
mod tests;

fn gate(private: bool, sheet: bool) -> Directions {
    Directions {
        to: true,
        from: private && sheet,
    }
}

fn focus(clicking: bool, parent_key: bool, sheet_key: bool) -> bool {
    sheet_key || (!clicking && parent_key)
}

// Reject the entire batch on a missing marker, reordered URL or extra
// item, including when writeObjects reported success.
fn readback(
    urls: &[String],
    nonce: &str,
    count: usize,
    mut read: impl FnMut(usize, bool, usize) -> Result<Vec<u8>>,
) -> Result<()> {
    if urls.is_empty() || urls.len() != count || nonce.is_empty() {
        return Err(CHANGED);
    }
    for (i, url) in urls.iter().enumerate() {
        if read(i, true, nonce.len())? != nonce.as_bytes()
            || read(i, false, url.len())? != url.as_bytes()
        {
            return Err(CHANGED);
        }
    }
    Ok(())
}

// The default button and all non-action exits are cancellation paths.
// Consume even a failed action. A late or repeated click cannot re-arm it.
struct Decision {
    version: isize,
    until: Instant,
    spent: std::cell::Cell<bool>,
}
impl Decision {
    fn decide(
        &self,
        copy: bool,
        check: impl FnOnce() -> Result<()>,
        sequence: impl Fn() -> isize,
        replace: impl FnOnce() -> Result<isize>,
    ) -> Result<isize> {
        if self.spent.replace(true) {
            return Err(CHANGED);
        }
        if !copy {
            return Err("canceled");
        }
        check()?;
        current(self.version, sequence(), self.until)?;
        let after = replace()?;
        if after <= self.version {
            return Err(CHANGED);
        }
        current(after, sequence(), self.until)?;
        Ok(after)
    }
}

// Use a deterministic file URL. No filesystem access or URL normalization
// on the UI thread. This is only called with paths from the sealed stage.
fn file_url(path: &std::path::Path) -> Result<String> {
    const DIGITS: &[u8] = b"0123456789ABCDEF";
    let path = path.to_str().ok_or(FAILED)?;
    if !path.starts_with('/')
        || path.len() > 4096
        || path.contains('\0')
        || path[1..]
            .split('/')
            .any(|part| matches!(part, "" | "." | ".."))
    {
        return Err(FAILED);
    }
    let mut url = String::from("file://");
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            url.push(byte as char);
        } else {
            url.push('%');
            url.push(DIGITS[(byte >> 4) as usize] as char);
            url.push(DIGITS[(byte & 15) as usize] as char);
        }
    }
    Ok(url)
}

pub(super) fn temporary_root(raw: &str) -> Result<PathBuf> {
    // Darwin may spell this as /var. Never traverse the /var symlink,
    // follow TMPDIR or accept an arbitrary container or redirected mount.
    let inner = raw
        .strip_prefix("/private")
        .unwrap_or(raw)
        .strip_prefix("/var/folders/")
        .ok_or(FAILED)?;
    let mut parts = inner.strip_suffix('/').unwrap_or(inner).split('/');
    for _ in 0..2 {
        let name = parts.next().ok_or(FAILED)?;
        if name.is_empty()
            || name.len() > 128
            || !name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
        {
            return Err(FAILED);
        }
    }
    if parts.next() != Some("T") || parts.next().is_some() {
        return Err(FAILED);
    }
    Ok(PathBuf::from("/private/var/folders").join(inner.trim_end_matches('/')))
}
const URI_LIMIT: usize = 3 * 4096 + 8;
fn current(expected: isize, actual: isize, until: Instant) -> Result<()> {
    if Instant::now() >= until {
        return Err("expired");
    }
    if expected <= 0 || expected != actual {
        return Err(CHANGED);
    }
    Ok(())
}

fn hex(c: u8) -> Result<u8> {
    match c {
        b'0'..=b'9' => Ok(c - b'0'),
        b'a'..=b'f' => Ok(c - b'a' + 10),
        b'A'..=b'F' => Ok(c - b'A' + 10),
        _ => Err(FAILED),
    }
}

// No URL parser normalization: reject host, credentials, query, fragments,
// escaped separators, file reference URLs and dot components before opening.
fn decode(raw: &[u8]) -> Result<PathBuf> {
    if raw.len() > URI_LIMIT {
        return Err(FAILED);
    }
    let mut input = raw.strip_prefix(b"file:///").ok_or(FAILED)?.iter().copied();
    let mut path = vec![b'/'];
    while let Some(c) = input.next() {
        let c = match c {
            b'%' => {
                let v =
                    hex(input.next().ok_or(FAILED)?)? * 16 + hex(input.next().ok_or(FAILED)?)?;
                if matches!(v, b'/' | b'\\' | 0) {
                    return Err(FAILED);
                }
                v
            }
            b'a'..=b'z'
            | b'A'..=b'Z'
            | b'0'..=b'9'
            | b'/'
            | b'-'
            | b'.'
            | b'_'
            | b'~'
            | b'!'
            | b'$'
            | b'&'
            | b'\''
            | b'('
            | b')'
            | b'*'
            | b'+'
            | b','
            | b';'
            | b'='
            | b'@'
            | b':' => c,
            _ => return Err(FAILED),
        };
        path.push(c);
        if path.len() > 4096 {
            return Err(FAILED);
        }
    }
    let text = String::from_utf8(path).map_err(|_| FAILED)?;
    // Do not touch Finder's network/automount roots even to stat the URL.
    let root = text[1..]
        .split('/')
        .next()
        .ok_or(FAILED)?
        .to_ascii_lowercase();
    if matches!(root.as_str(), "net" | "network" | "volumes" | "automount")
        || !text[1..].split('/').all(super::unix::component)
    {
        return Err(FAILED);
    }
    Ok(PathBuf::from(text))
}

fn paths(items: Vec<Option<Vec<u8>>>) -> Result<Option<Vec<PathBuf>>> {
    if items.len() > 64 {
        return Err(FAILED);
    }
    if items.iter().all(Option::is_none) {
        return Ok(None);
    }
    let mut result = Vec::new();
    let mut unique = HashSet::new();
    for item in items {
        let path = decode(&item.ok_or(FAILED)?)?;
        if !unique.insert(path.clone()) {
            return Err(FAILED);
        }
        result.push(path);
    }
    Ok(Some(result))
}

// FinderInfo has a big-endian type code and flags at offsets 0 and 8.
// Never resolve aliases or follow resource forks.
fn finder_info(data: &[u8]) -> bool {
    data.len() == 32 && &data[..4] != b"alis" && data[8] & 0x80 == 0
}
