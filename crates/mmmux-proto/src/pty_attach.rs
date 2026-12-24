//! Ordered, credit-windowed v2.0 PTY attach framing (`H1-A6/H1-A7`).
//!
//! Enforces strict monotonic byte offsets and cumulative consumer credits
//! (`0 <= sent_bytes - consumed_bytes <= window_bytes`) across both output
//! (`128 KiB` default, `256 KiB` max, `64 KiB` frame cap) and input
//! (`32 KiB` default, `4 KiB` frame cap) directions.

use crate::frames::{PROTOCOL_VERSION_V2, ProtoError, ProtoErrorCode};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};

/// Default output credit window (`daemon -> relay -> client`).
pub const PTY_OUTPUT_DEFAULT_WINDOW_BYTES: u64 = 128 * 1024;
/// Maximum output credit window (`daemon -> relay -> client`).
pub const PTY_OUTPUT_MAX_WINDOW_BYTES: u64 = 256 * 1024;
/// Maximum single output `Data` frame payload bytes (`64 KiB`).
pub const PTY_OUTPUT_MAX_FRAME_BYTES: usize = 64 * 1024;

/// Default input credit window (`client -> relay -> daemon`).
pub const PTY_INPUT_WINDOW_BYTES: u64 = 32 * 1024;
/// Maximum single input `Data` frame payload bytes (`4 KiB`).
pub const PTY_INPUT_MAX_FRAME_BYTES: usize = 4 * 1024;

/// Maximum terminal resize columns or rows.
pub const PTY_MAX_RESIZE_DIM: u16 = 1000;
/// Bounded per-stream control channel capacity (`Resize`, `Detach`, `Closed`, `Credit`, `Eof`).
pub const PTY_CONTROL_QUEUE_CAP: usize = 32;
/// Bounded per-stream data channel capacity (`Data`).
pub const PTY_DATA_QUEUE_CAP: usize = 32;

/// Attachment read/write access mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PtyAttachMode {
    ReadOnly,
    ReadWrite,
}

/// Stream direction for `Data`, `Credit`, and `Eof` frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PtyStreamDirection {
    Output,
    Input,
}

/// Ordered credit-windowed PTY attach sub-protocol frames carried inside `ControlFrameV2::PtyAttachV2`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum PtyAttachFrameV2 {
    Open {
        protocol_version: u16,
        attach_id: String,
        request_id: String,
        device_id: String,
        terminal_id: String,
        rw_mode: PtyAttachMode,
        cols: u16,
        rows: u16,
        output_window_bytes: u64,
        input_window_bytes: u64,
        caller_principal: String,
    },
    Opened {
        protocol_version: u16,
        attach_id: String,
        terminal_id: String,
        rw_mode: PtyAttachMode,
        output_window_bytes: u64,
        input_window_bytes: u64,
        writer_lease_granted: bool,
        terminal_generation: u64,
    },
    Data {
        protocol_version: u16,
        attach_id: String,
        direction: PtyStreamDirection,
        offset: u64,
        data_b64: String,
    },
    Credit {
        protocol_version: u16,
        attach_id: String,
        direction: PtyStreamDirection,
        consumed_bytes: u64,
    },
    Resize {
        protocol_version: u16,
        attach_id: String,
        cols: u16,
        rows: u16,
    },
    Detach {
        protocol_version: u16,
        attach_id: String,
    },
    Eof {
        protocol_version: u16,
        attach_id: String,
        direction: PtyStreamDirection,
    },
    Closed {
        protocol_version: u16,
        attach_id: String,
        code: String,
        reason: String,
    },
}

impl PtyAttachFrameV2 {
    pub fn protocol_version(&self) -> u16 {
        match self {
            Self::Open {
                protocol_version, ..
            }
            | Self::Opened {
                protocol_version, ..
            }
            | Self::Data {
                protocol_version, ..
            }
            | Self::Credit {
                protocol_version, ..
            }
            | Self::Resize {
                protocol_version, ..
            }
            | Self::Detach {
                protocol_version, ..
            }
            | Self::Eof {
                protocol_version, ..
            }
            | Self::Closed {
                protocol_version, ..
            } => *protocol_version,
        }
    }

    pub fn attach_id(&self) -> &str {
        match self {
            Self::Open { attach_id, .. }
            | Self::Opened { attach_id, .. }
            | Self::Data { attach_id, .. }
            | Self::Credit { attach_id, .. }
            | Self::Resize { attach_id, .. }
            | Self::Detach { attach_id, .. }
            | Self::Eof { attach_id, .. }
            | Self::Closed { attach_id, .. } => attach_id,
        }
    }

    /// Decode base64 payload bytes for a `Data` frame, enforcing direction frame size cap.
    pub fn decode_data_bytes(&self) -> Result<Vec<u8>, ProtoError> {
        let Self::Data {
            direction,
            data_b64,
            ..
        } = self
        else {
            return Err(ProtoError::new(
                ProtoErrorCode::InvalidField,
                "decode_data_bytes called on non-Data frame",
            ));
        };
        let bytes = STANDARD.decode(data_b64.as_bytes()).map_err(|e| {
            ProtoError::new(ProtoErrorCode::InvalidField, format!("invalid base64: {e}"))
        })?;
        let max_len = match direction {
            PtyStreamDirection::Output => PTY_OUTPUT_MAX_FRAME_BYTES,
            PtyStreamDirection::Input => PTY_INPUT_MAX_FRAME_BYTES,
        };
        if bytes.is_empty() || bytes.len() > max_len {
            return Err(ProtoError::new(
                ProtoErrorCode::FrameTooLarge,
                format!(
                    "{direction:?} data frame len {} must be within 1..={max_len}",
                    bytes.len()
                ),
            ));
        }
        Ok(bytes)
    }

    /// Validate wire fields, protocol version, dimensions, and frame-size caps.
    pub fn validate(&self) -> Result<(), ProtoError> {
        if self.protocol_version() != PROTOCOL_VERSION_V2 {
            return Err(ProtoError::new(
                ProtoErrorCode::UnsupportedProtocolVersion,
                format!(
                    "expected protocol_version {PROTOCOL_VERSION_V2}, got {}",
                    self.protocol_version()
                ),
            ));
        }
        if self.attach_id().trim().is_empty() {
            return Err(ProtoError::new(
                ProtoErrorCode::InvalidField,
                "attach_id must not be empty",
            ));
        }

        match self {
            Self::Open {
                request_id,
                device_id,
                terminal_id,
                cols,
                rows,
                output_window_bytes,
                input_window_bytes,
                caller_principal,
                ..
            } => {
                for (name, val) in [
                    ("request_id", request_id.as_str()),
                    ("device_id", device_id.as_str()),
                    ("terminal_id", terminal_id.as_str()),
                    ("caller_principal", caller_principal.as_str()),
                ] {
                    if val.trim().is_empty() {
                        return Err(ProtoError::new(
                            ProtoErrorCode::InvalidField,
                            format!("{name} must not be empty"),
                        ));
                    }
                }
                check_dims(*cols, *rows)?;
                if *output_window_bytes == 0 || *output_window_bytes > PTY_OUTPUT_MAX_WINDOW_BYTES {
                    return Err(ProtoError::new(
                        ProtoErrorCode::InvalidField,
                        format!(
                            "output_window_bytes must be within 1..={PTY_OUTPUT_MAX_WINDOW_BYTES}"
                        ),
                    ));
                }
                if *input_window_bytes == 0 || *input_window_bytes > PTY_INPUT_WINDOW_BYTES {
                    return Err(ProtoError::new(
                        ProtoErrorCode::InvalidField,
                        format!("input_window_bytes must be within 1..={PTY_INPUT_WINDOW_BYTES}"),
                    ));
                }
            }
            Self::Opened {
                terminal_id,
                output_window_bytes,
                input_window_bytes,
                terminal_generation,
                ..
            } => {
                if terminal_id.trim().is_empty() {
                    return Err(ProtoError::new(
                        ProtoErrorCode::InvalidField,
                        "terminal_id must not be empty",
                    ));
                }
                if *terminal_generation == 0 {
                    return Err(ProtoError::new(
                        ProtoErrorCode::InvalidField,
                        "terminal_generation must be >= 1",
                    ));
                }
                if *output_window_bytes == 0 || *output_window_bytes > PTY_OUTPUT_MAX_WINDOW_BYTES {
                    return Err(ProtoError::new(
                        ProtoErrorCode::InvalidField,
                        format!(
                            "output_window_bytes must be within 1..={PTY_OUTPUT_MAX_WINDOW_BYTES}"
                        ),
                    ));
                }
                if *input_window_bytes == 0 || *input_window_bytes > PTY_INPUT_WINDOW_BYTES {
                    return Err(ProtoError::new(
                        ProtoErrorCode::InvalidField,
                        format!("input_window_bytes must be within 1..={PTY_INPUT_WINDOW_BYTES}"),
                    ));
                }
            }
            Self::Data { .. } => {
                let _ = self.decode_data_bytes()?;
            }
            Self::Credit { .. } | Self::Detach { .. } | Self::Eof { .. } => {}
            Self::Resize { cols, rows, .. } => check_dims(*cols, *rows)?,
            Self::Closed { code, .. } => {
                if code.trim().is_empty() {
                    return Err(ProtoError::new(
                        ProtoErrorCode::InvalidField,
                        "closed code must not be empty",
                    ));
                }
            }
        }
        Ok(())
    }
}

fn check_dims(cols: u16, rows: u16) -> Result<(), ProtoError> {
    if cols == 0 || rows == 0 || cols > PTY_MAX_RESIZE_DIM || rows > PTY_MAX_RESIZE_DIM {
        return Err(ProtoError::new(
            ProtoErrorCode::InvalidField,
            format!("cols/rows must be within 1..={PTY_MAX_RESIZE_DIM}"),
        ));
    }
    Ok(())
}

/// Unidirectional ordered byte-credit flow control window:
/// `0 <= sent_bytes - consumed_bytes <= window_bytes`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreditWindow {
    window_bytes: u64,
    max_frame_bytes: usize,
    sent_bytes: u64,
    consumed_bytes: u64,
}

impl CreditWindow {
    pub fn new(window_bytes: u64, max_frame_bytes: usize) -> Result<Self, ProtoError> {
        if window_bytes == 0 || max_frame_bytes == 0 {
            return Err(ProtoError::new(
                ProtoErrorCode::InvalidField,
                "window_bytes and max_frame_bytes must be > 0",
            ));
        }
        Ok(Self {
            window_bytes,
            max_frame_bytes,
            sent_bytes: 0,
            consumed_bytes: 0,
        })
    }

    pub fn window_bytes(&self) -> u64 {
        self.window_bytes
    }

    pub fn max_frame_bytes(&self) -> usize {
        self.max_frame_bytes
    }

    pub fn sent_bytes(&self) -> u64 {
        self.sent_bytes
    }

    pub fn consumed_bytes(&self) -> u64 {
        self.consumed_bytes
    }

    pub fn in_flight_bytes(&self) -> u64 {
        self.sent_bytes.saturating_sub(self.consumed_bytes)
    }

    pub fn available_bytes(&self) -> u64 {
        self.window_bytes.saturating_sub(self.in_flight_bytes())
    }

    pub fn can_send(&self, len: usize) -> bool {
        len > 0 && len <= self.max_frame_bytes && (len as u64) <= self.available_bytes()
    }

    /// Record an ordered `Data` frame at `offset` of `len` bytes.
    /// Rejects non-monotonic offsets, oversized frames, or window overflow.
    pub fn record_send(&mut self, offset: u64, len: usize) -> Result<u64, ProtoError> {
        if offset != self.sent_bytes {
            return Err(ProtoError::new(
                ProtoErrorCode::InvalidField,
                format!(
                    "non-monotonic data offset {offset}, expected {}",
                    self.sent_bytes
                ),
            ));
        }
        if len == 0 || len > self.max_frame_bytes {
            return Err(ProtoError::new(
                ProtoErrorCode::FrameTooLarge,
                format!("data len {len} outside 1..={}", self.max_frame_bytes),
            ));
        }
        let len_u64 = len as u64;
        if len_u64 > self.available_bytes() {
            return Err(ProtoError::new(
                ProtoErrorCode::CreditExceeded,
                format!(
                    "credit window exceeded: need {len_u64}, available {}",
                    self.available_bytes()
                ),
            ));
        }
        self.sent_bytes = self
            .sent_bytes
            .checked_add(len_u64)
            .ok_or_else(|| ProtoError::new(ProtoErrorCode::InvalidField, "offset overflow"))?;
        Ok(self.sent_bytes)
    }

    /// Advance cumulative `consumed_bytes` after downstream consumer drains bytes.
    /// Rejects regressive or over-acknowledged credits (`consumed_bytes > sent_bytes`).
    pub fn advance_credit(&mut self, new_consumed: u64) -> Result<u64, ProtoError> {
        if new_consumed < self.consumed_bytes || new_consumed > self.sent_bytes {
            return Err(ProtoError::new(
                ProtoErrorCode::CreditExceeded,
                format!(
                    "invalid credit {new_consumed}: must be within {}..={}",
                    self.consumed_bytes, self.sent_bytes
                ),
            ));
        }
        self.consumed_bytes = new_consumed;
        Ok(self.available_bytes())
    }
}
