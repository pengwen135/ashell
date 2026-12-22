//! Negotiated session state is independent of the installed runtime and of
//! local grants. A partial IPC update only replaces the capabilities it names.
use super::{Sharing, State};
use serde::Serialize;
use serde_json::{json, Value};
use std::io;

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Status {
    #[default]
    Unknown,
    Negotiating,
    Allowed,
    Denied,
}

impl Status {
    fn confirmed(self) -> Option<bool> {
        match self {
            Self::Allowed => Some(true),
            Self::Denied => Some(false),
            Self::Negotiating | Self::Unknown => None,
        }
    }

    fn update(self, p: &Value, key: &str, state: &str) -> Option<Self> {
        let dynamic = key == "dynamicResolution";
        let value = p.get(key);
        let status = match p.get(state) {
            Some(s) => match s.as_str()? {
                "unknown" => Self::Unknown,
                "negotiating" => Self::Negotiating,
                "allowed" => Self::Allowed,
                "denied" => Self::Denied,
                _ => return None,
            },
            None => match value {
                None => return Some(self),
                // Legacy file availability cannot prove a redirected path.
                Some(Value::Bool(true)) if key == "fileTransfer" => {
                    return Some(if self == Self::Denied {
                        self
                    } else {
                        Self::Unknown
                    });
                }
                Some(Value::Bool(true)) => Self::Allowed,
                Some(Value::Bool(false)) if !dynamic => Self::Denied,
                Some(Value::Bool(false) | Value::Null) => Self::Unknown,
                _ => return None,
            },
        };
        // DISP's wire boolean means "usable now", even while negotiating.
        if let Some(v) = value {
            let consistent = if dynamic {
                v.as_bool() == Some(status == Self::Allowed)
            } else {
                match status.confirmed() {
                    Some(b) => v.as_bool() == Some(b),
                    None => v.is_null(),
                }
            };
            if !consistent {
                return None;
            }
        }
        Some(status)
    }

    fn authorized(self, grant: bool) -> Self {
        if grant {
            self
        } else {
            Self::Unknown
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Capabilities {
    drive: Status,
    text: Status,
    display: Status,
}

impl Capabilities {
    fn merge(self, p: &Value) -> Option<Self> {
        let fields = p.as_object()?;
        if fields.keys().any(|k| {
            !matches!(
                k.as_str(),
                "fileTransfer"
                    | "fileTransferState"
                    | "textClipboard"
                    | "textClipboardState"
                    | "dynamicResolution"
                    | "dynamicResolutionState"
            )
        }) {
            return None;
        }
        Some(Self {
            drive: self.drive.update(p, "fileTransfer", "fileTransferState")?,
            text: self.text.update(p, "textClipboard", "textClipboardState")?,
            display: self
                .display
                .update(p, "dynamicResolution", "dynamicResolutionState")?,
        })
    }

    pub(super) fn payload(self, grant: Sharing) -> Value {
        let drive = self.drive.authorized(grant.drive);
        let text = self.text.authorized(grant.text());
        json!({
            "fileTransfer": drive.confirmed(), "fileTransferState":drive,
            "textClipboard": text.confirmed(), "textClipboardState":text,
            "dynamicResolution":self.display == Status::Allowed,"dynamicResolutionState":self.display,
        })
    }
}

impl State {
    pub(super) fn update_caps(&mut self, p: &Value) -> io::Result<Option<Capabilities>> {
        if self.size.is_none() || self.closed || self.revoked || self.certificate.is_some() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut next = self
            .capabilities
            .unwrap_or_default()
            .merge(p)
            .ok_or(io::ErrorKind::InvalidData)?;
        if self.drive_retired {
            next.drive = Status::Denied;
        }
        Ok((self.capabilities.replace(next) != Some(next)).then_some(next))
    }

    pub(super) fn retire_drive(&mut self) {
        self.drive_retired = true;
        self.capabilities.get_or_insert_with(Default::default).drive = Status::Denied;
    }

    pub(super) fn drive_denied(&self) -> bool {
        self.capabilities.is_some_and(|c| c.drive == Status::Denied)
    }

    pub(super) fn text_allowed(&self) -> bool {
        self.capabilities.is_some_and(|c| c.text == Status::Allowed)
    }
    pub(super) fn text_denied(&self) -> bool {
        self.capabilities.is_some_and(|c| c.text == Status::Denied)
    }

    pub(super) fn can_resize(&self) -> bool {
        self.capabilities
            .is_some_and(|c| c.display == Status::Allowed)
    }
}
