//! CLIPBOARD file targets only. Each advertised file list must describe
//! the very same ordered batch. Never fall through from a failed cut check.
use super::{Result, FAILED};
use crate::service::rdp::file_clipboard::unix;
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

pub(super) const MAX: usize = 96 * 1024;
pub(super) const COUNT: usize = 128;

fn hex(c: u8) -> Result<u8> {
    match c {
        b'0'..=b'9' => Ok(c - b'0'),
        b'a'..=b'f' => Ok(c - b'a' + 10),
        b'A'..=b'F' => Ok(c - b'A' + 10),
        _ => Err(FAILED),
    }
}

fn uri(line: &[u8]) -> Result<PathBuf> {
    let raw = line.strip_prefix(b"file:///").ok_or(FAILED)?;
    let mut bytes = vec![b'/'];
    let mut it = raw.iter().copied();
    while let Some(c) = it.next() {
        let byte = match c {
            b'%' => {
                let b = hex(it.next().ok_or(FAILED)?)? * 16 + hex(it.next().ok_or(FAILED)?)?;
                if matches!(b, 0 | b'/' | b'\\') {
                    return Err(FAILED);
                }
                b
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
        bytes.push(byte);
        if bytes.len() > 4096 {
            return Err(FAILED);
        }
    }
    let text = String::from_utf8(bytes).map_err(|_| FAILED)?;
    if !text[1..].split('/').all(unix::component) {
        return Err(FAILED);
    }
    Ok(PathBuf::from(text))
}

pub(super) fn parse(data: &[u8], gnome: bool) -> Result<Vec<PathBuf>> {
    if data.is_empty() || data.len() > MAX || data.contains(&0) {
        return Err(FAILED);
    }
    let crlf = data.windows(2).any(|p| p == b"\r\n");
    let mut parts = data.split_inclusive(|&b| b == b'\n');
    if gnome {
        let header = parts.next().ok_or(FAILED)?;
        let expected: &[u8] = if crlf { b"copy\r\n" } else { b"copy\n" };
        if header != expected {
            return Err(FAILED);
        }
    }
    let mut result = Vec::new();
    let mut names = HashSet::new();
    for part in parts.by_ref() {
        let line = if part.ends_with(b"\n") {
            if crlf {
                part.strip_suffix(b"\r\n").ok_or(FAILED)?
            } else {
                &part[..part.len() - 1]
            }
        } else {
            part
        };
        if result.len() >= 64 {
            return Err(FAILED);
        }
        let path = uri(line)?;
        let name = path.file_name().and_then(|n| n.to_str()).ok_or(FAILED)?;
        if !safe_file(name) || !names.insert(name.to_uppercase().to_lowercase()) {
            return Err(FAILED);
        }
        result.push(path);
    }
    if result.is_empty() {
        return Err(FAILED);
    }
    Ok(result)
}

pub(super) fn safe_file(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    !lower.ends_with(".desktop") && !lower.ends_with(".directory")
}
pub(super) fn combine(
    lists: Vec<Vec<PathBuf>>,
    kde: Option<&[u8]>,
) -> Result<Option<Vec<PathBuf>>> {
    if kde.is_some_and(|s| s != b"0") {
        return Err(FAILED);
    }
    let mut it = lists.into_iter();
    let Some(first) = it.next() else {
        return if kde.is_some() { Err(FAILED) } else { Ok(None) };
    };
    if first.is_empty() || it.any(|other| other != first) {
        return Err(FAILED);
    }
    Ok(Some(first))
}

fn encode(path: &Path, out: &mut Vec<u8>) -> Result<()> {
    let s = path
        .to_str()
        .filter(|s| s.starts_with('/') && s.len() <= 4096)
        .ok_or(FAILED)?;
    out.extend_from_slice(b"file://");
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"/._~-".contains(&b) {
            out.push(b);
        } else {
            out.extend_from_slice(&[b'%', HEX[(b >> 4) as usize], HEX[(b & 15) as usize]]);
        }
    }
    Ok(())
}

pub(super) struct Copies {
    pub(super) uris: Vec<u8>,
    pub(super) gnome: Vec<u8>,
}
impl Copies {
    pub(super) fn new(files: &[PathBuf]) -> Result<Self> {
        if !(1..=64).contains(&files.len()) {
            return Err(FAILED);
        }
        let mut uris = Vec::new();
        let mut gnome = b"copy".to_vec();
        for path in files {
            if !path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(safe_file)
            {
                return Err(FAILED);
            }
            let from = uris.len();
            encode(path, &mut uris)?;
            gnome.push(b'\n');
            gnome.extend_from_slice(&uris[from..]);
            uris.extend_from_slice(b"\r\n");
            if uris.len() > MAX || gnome.len() > MAX {
                return Err(FAILED);
            }
        }
        Ok(Self { uris, gnome })
    }
}
