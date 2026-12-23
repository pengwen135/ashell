use super::{Session, State};
use serde::Deserialize;
use serde_json::Value;
use std::{
    hash::{BuildHasher, RandomState},
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

// A fresh, user-requested create is the only downgrade boundary. Remember
// no credentials, grants, certificate decisions or handles across sessions.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct RetryKey(u64);

static RETRIES: Mutex<Vec<(RetryKey, Instant)>> = Mutex::new(Vec::new());
impl RetryKey {
    pub(super) fn new(target: impl std::hash::Hash) -> Self {
        static HASH: LazyLock<RandomState> = LazyLock::new(RandomState::new);
        Self(HASH.hash_one(target))
    }
    pub(super) fn arm(self) {
        let mut pending = RETRIES.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        pending.retain(|&(key, until)| key != self && until > now);
        if pending.len() >= 64 {
            pending.remove(0);
        }
        pending.push((self, now + Duration::from_secs(600)));
    }
    pub(super) fn take(self) -> bool {
        let mut pending = RETRIES.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        pending.retain(|&(_, until)| until > now);
        if let Some(i) = pending.iter().position(|&(key, _)| key == self) {
            pending.remove(i);
            return true;
        }
        false
    }
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(try_from = "String")]
pub(super) enum Mode {
    #[default]
    Auto,
    Thirty,
    Sixty,
}

impl TryFrom<String> for Mode {
    type Error = &'static str;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        match value.as_str() {
            "auto" => Ok(Self::Auto),
            "30" => Ok(Self::Thirty),
            "60" => Ok(Self::Sixty),
            _ => Err("invalid frame mode"),
        }
    }
}

impl Mode {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Thirty => "30",
            Self::Sixty => "60",
        }
    }
}

#[derive(Default)]
pub(super) struct Link {
    pub(super) retry: Option<RetryKey>,
    pub(super) enabled: bool,
    pub(super) dirty: bool,
    pub(super) snapshot: Option<Value>,
}

pub(super) fn mode(p: &Value) -> Option<&str> {
    let name = p["mode"].as_str()?;
    (p.as_object()?.len() == 1 && matches!(name, "auto" | "30" | "60")).then_some(name)
}

pub(super) fn snapshot(mut p: Value) -> Option<Value> {
    let fields = p.as_object_mut()?;
    let mode = fields.get("mode")?.as_str()?;
    let fps = fields.get("targetFps")?.as_u64()?;
    if !matches!(mode, "auto" | "30" | "60") || fps == 0 || fps > if mode == "30" { 30 } else { 60 }
    {
        return None;
    }
    for (k, v) in fields.iter() {
        if !match k.as_str() {
            "mode" | "targetFps" => true,
            "codec" => matches!(v.as_str(), Some("gdi" | "avc420" | "avc444")),
            "decoder" => matches!(v.as_str(), Some("software" | "hardware")),
            "sharedTexture" => v.is_boolean(),
            "decodeLuid" => v.as_u64().is_some_and(|n| n != 0),
            "rttMs" | "capsVersion" | "hardwarePictures" | "firstSubresource" => {
                v.as_u64().is_some_and(|n| n <= u32::MAX.into())
            }
            "fallbackReason" => matches!(
                v.as_str(),
                Some("sdk" | "server" | "device" | "adapter" | "transport" | "overlay")
            ),
            _ => false,
        } {
            return None;
        }
    }
    let caps = fields
        .remove("capsVersion")
        .and_then(|v| v.as_u64())
        .unwrap_or_default();
    let pictures = fields
        .remove("hardwarePictures")
        .and_then(|v| v.as_u64())
        .unwrap_or_default();
    if fields.get("decoder").is_some_and(|v| v == "hardware")
        && (pictures == 0
            || caps == 0
            || !matches!(fields.get("codec")?.as_str(), Some("avc420" | "avc444")))
    {
        return None;
    }
    if let Some(luid) = fields.remove("decodeLuid") {
        let index = fields.remove("firstSubresource")?.as_u64()?;
        if fields.get("decoder")?.as_str()? != "hardware" {
            return None;
        }
        log::trace!(
            "RDP decoder adapter={:#x} first subresource={index}",
            luid.as_u64()?
        );
    }
    if fields.contains_key("firstSubresource") {
        return None;
    }
    log::trace!(
        "RDP graphics negotiated={caps:#x} codec={:?} hardware pictures={pictures}",
        fields.get("codec")
    );
    Some(p)
}

impl State {
    pub(super) fn graphics_snapshot(&self) -> Option<Value> {
        let snapshot = self.pacing.snapshot.clone()?;
        #[cfg(all(windows, feature = "desktop"))]
        let snapshot = self.shared.texture.status(snapshot);
        Some(snapshot)
    }
}

impl Session {
    pub(super) fn publish_pacing(&self, state: &mut State) {
        state.pacing.dirty = false;
        if let (Some(view), Some(snapshot)) = (&state.view, state.graphics_snapshot()) {
            if !state.moving() && !state.revoked && !state.closed && !view.tx.is_closed() {
                state.pacing.dirty =
                    view.tx.capacity() <= 2 || !self.notify(state, view, "frameState", snapshot);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn avc_reconnect_is_scoped_and_consumed_once() {
        let key = RetryKey::new((7, "rdp.example", "owner", 3389));
        key.arm();
        key.arm();
        assert!(!RetryKey::new((7, "rdp.example", "guest", 3389)).take());
        assert!(!RetryKey::new((7, "rdp.example", "owner", 3390)).take());
        assert!(key.take());
        assert!(!key.take());
    }

    #[test]
    fn creation_defaults_to_auto_and_requires_string_caps() {
        let parse = |p: Value| {
            serde_json::from_value::<super::super::Create>(p).map(|c| c.frame_mode.name())
        };
        let mut p = json!({"hostId":1,"width":200,"height":200});
        assert_eq!(parse(p.clone()).unwrap(), "auto");
        for mode in ["auto", "30", "60"] {
            p["frameMode"] = json!(mode);
            assert_eq!(parse(p.clone()).unwrap(), mode);
        }
        for invalid in [Value::Null, json!(60), json!("120"), json!({"auto":null})] {
            p["frameMode"] = invalid;
            assert!(parse(p.clone()).is_err());
        }
    }

    #[test]
    fn only_verified_graphics_reach_the_controller() {
        for bad in [json!(30), json!("120"), Value::Null] {
            assert!(mode(&json!({"mode":bad})).is_none());
        }
        assert!(mode(&json!({"mode":"auto","handle":4})).is_none());
        let mut p = json!({"mode":"30","targetFps":30,"capsVersion":8,
            "hardwarePictures":0,"codec":"avc420","decoder":"hardware"});
        assert!(snapshot(p.clone()).is_none());
        p["hardwarePictures"] = 1.into();
        let clean = snapshot(p.clone()).unwrap();
        assert!(clean.get("hardwarePictures").is_none() && clean.get("rttMs").is_none());
        p["targetFps"] = 60.into();
        assert!(snapshot(p).is_none());
    }
}
