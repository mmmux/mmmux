//! Non-blocking, credit-windowed `PtyAttachV2` host responder with
//! two-phase live authorization, generation-fenced RAII single-writer
//! leases, and non-destructive detach.

use crate::guard::{DEFAULT_APPROVAL_HOLD_TIMEOUT, GuardOutcome, LocalGuardPipeline};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use mmmux_proto::authz::IngressAuthority;
use mmmux_proto::entitlement::{Capability, EntitlementTicket};
use mmmux_proto::frames::{ApprovalHoldV2, ControlFrameV2, PROTOCOL_VERSION_V2};
use mmmux_proto::pty_attach::{
    CreditWindow, PTY_CONTROL_QUEUE_CAP, PTY_DATA_QUEUE_CAP, PTY_INPUT_MAX_FRAME_BYTES,
    PTY_INPUT_WINDOW_BYTES, PTY_OUTPUT_MAX_FRAME_BYTES, PTY_OUTPUT_MAX_WINDOW_BYTES,
    PtyAttachFrameV2, PtyAttachMode, PtyStreamDirection,
};
use serde_json::json;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, watch};

/// Unforgeable proof token minted only after live PTY capability + authority checks pass.
#[derive(Debug)]
pub struct VerifiedPtyCapability {
    _private: (),
}

/// Default bounded concurrent `PtyAttachV2` streams per host daemon.
pub const DEFAULT_MAX_CONCURRENT_ATTACHES: usize = 32;

/// Parameters passed to [`PtyTerminalBackend::open_session`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PtyOpenSpec {
    pub terminal_id: String,
    pub cols: u16,
    pub rows: u16,
    pub rw_mode: PtyAttachMode,
}

/// Outcome of a single cancellation-safe bounded PTY output read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PtyReadOutcome {
    Data(Vec<u8>),
    Eof,
}

/// Attached terminal session handle used by [`PtyAttachHostManager`].
pub trait PtyTerminalHandle: Send + Sync {
    /// Current generation of the underlying terminal session (`>= 1`).
    fn terminal_generation(&self) -> u64;

    /// Wait for output bytes and atomically pop at most `max_bytes`.
    /// Implementations must remain cancellation-safe across `tokio::select!`.
    fn read_output(
        &self,
        max_bytes: usize,
    ) -> Pin<Box<dyn Future<Output = Result<PtyReadOutcome, String>> + Send + '_>>;

    /// Write decoded input bytes to the terminal.
    fn write_input(&self, data: &[u8]) -> Result<(), String>;

    /// Apply a terminal window resize (`cols x rows`).
    fn resize(&self, cols: u16, rows: u16) -> Result<(), String>;

    /// Close logical input direction only without synthesizing Ctrl-D (`0x04`).
    fn close_input_eof(&self) -> Result<(), String>;

    /// Detach this bridge without killing the underlying shell or terminal.
    fn detach(&self);
}

/// Backend resolver for live local terminal sessions.
pub trait PtyTerminalBackend: Send + Sync {
    /// Verify `terminal_id` exists and return its current generation (`>= 1`).
    fn terminal_generation(&self, terminal_id: &str) -> Result<u64, String>;

    /// Open an attachment handle for `terminal_id`.
    fn open_session(&self, spec: PtyOpenSpec) -> Result<Arc<dyn PtyTerminalHandle>, String>;
}

#[derive(Debug, Clone)]
struct WriterLeaseEntry {
    attach_id: String,
    lease_generation: u64,
    terminal_generation: u64,
}

/// Generation-fenced single-writer lease table keyed by `terminal_id`.
#[derive(Debug, Default)]
pub struct WriterLeaseTable {
    leases: Mutex<HashMap<String, WriterLeaseEntry>>,
    next_lease_gen: AtomicU64,
}

impl WriterLeaseTable {
    pub fn new() -> Self {
        Self {
            leases: Mutex::new(HashMap::new()),
            next_lease_gen: AtomicU64::new(1),
        }
    }

    pub fn try_acquire(
        self: &Arc<Self>,
        terminal_id: &str,
        attach_id: &str,
        terminal_generation: u64,
    ) -> Option<PtyWriterLeaseGuard> {
        let mut guard = self.leases.lock().unwrap_or_else(|e| e.into_inner());
        if guard.contains_key(terminal_id) {
            return None;
        }
        let lease_generation = self.next_lease_gen.fetch_add(1, Ordering::AcqRel);
        guard.insert(
            terminal_id.to_owned(),
            WriterLeaseEntry {
                attach_id: attach_id.to_owned(),
                lease_generation,
                terminal_generation,
            },
        );
        Some(PtyWriterLeaseGuard {
            table: Arc::clone(self),
            terminal_id: terminal_id.to_owned(),
            attach_id: attach_id.to_owned(),
            lease_generation,
            terminal_generation,
        })
    }

    pub fn has_lease(&self, terminal_id: &str) -> bool {
        let guard = self.leases.lock().unwrap_or_else(|e| e.into_inner());
        guard.contains_key(terminal_id)
    }
}

/// RAII generation-fenced writer lease guard.
///
/// Only removes the lease entry on drop if both `attach_id` and
/// `lease_generation` still match the active entry.
#[derive(Debug)]
pub struct PtyWriterLeaseGuard {
    table: Arc<WriterLeaseTable>,
    terminal_id: String,
    attach_id: String,
    lease_generation: u64,
    terminal_generation: u64,
}

impl PtyWriterLeaseGuard {
    pub fn verify_live(&self, current_terminal_generation: u64) -> bool {
        let guard = self.table.leases.lock().unwrap_or_else(|e| e.into_inner());
        guard.get(&self.terminal_id).is_some_and(|entry| {
            entry.attach_id == self.attach_id
                && entry.lease_generation == self.lease_generation
                && entry.terminal_generation == self.terminal_generation
                && entry.terminal_generation == current_terminal_generation
        })
    }
}

impl Drop for PtyWriterLeaseGuard {
    fn drop(&mut self) {
        let mut guard = self.table.leases.lock().unwrap_or_else(|e| e.into_inner());
        let matches = guard.get(&self.terminal_id).is_some_and(|entry| {
            entry.attach_id == self.attach_id && entry.lease_generation == self.lease_generation
        });
        if matches {
            guard.remove(&self.terminal_id);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct StreamOriginBinding {
    origin_conn_id: String,
    trusted_caller_principal: String,
    authority: IngressAuthority,
    client_attach_id: String,
}

struct ActiveStreamHandle {
    control_tx: mpsc::Sender<PtyAttachFrameV2>,
    data_tx: mpsc::Sender<PtyAttachFrameV2>,
    cancel_tx: watch::Sender<bool>,
    phase_approved: Arc<AtomicBool>,
    origin: StreamOriginBinding,
}

struct StreamRegistrationGuard {
    attach_id: String,
    streams: Arc<Mutex<HashMap<String, ActiveStreamHandle>>>,
    _permit: OwnedSemaphorePermit,
}

impl Drop for StreamRegistrationGuard {
    fn drop(&mut self) {
        let mut guard = self.streams.lock().unwrap_or_else(|e| e.into_inner());
        guard.remove(&self.attach_id);
    }
}

/// Non-blocking host responder for `ControlFrameV2::PtyAttachV2`.
pub struct PtyAttachHostManager {
    guard: Arc<LocalGuardPipeline>,
    entitlement: Arc<RwLock<EntitlementTicket>>,
    local_device_id: String,
    backend: Arc<dyn PtyTerminalBackend>,
    writer_leases: Arc<WriterLeaseTable>,
    concurrency: Arc<Semaphore>,
    streams: Arc<Mutex<HashMap<String, ActiveStreamHandle>>>,
    policy_revocation_tx: watch::Sender<u64>,
    policy_revocation_seq: AtomicU64,
    active_hosted_session_epoch: AtomicU64,
    hold_timeout: RwLock<Duration>,
}

impl PtyAttachHostManager {
    pub fn new(
        guard: Arc<LocalGuardPipeline>,
        entitlement: Arc<RwLock<EntitlementTicket>>,
        local_device_id: String,
        backend: Arc<dyn PtyTerminalBackend>,
    ) -> Self {
        Self::with_limits(
            guard,
            entitlement,
            local_device_id,
            backend,
            DEFAULT_MAX_CONCURRENT_ATTACHES,
            DEFAULT_APPROVAL_HOLD_TIMEOUT,
        )
    }

    pub fn with_limits(
        guard: Arc<LocalGuardPipeline>,
        entitlement: Arc<RwLock<EntitlementTicket>>,
        local_device_id: String,
        backend: Arc<dyn PtyTerminalBackend>,
        max_streams: usize,
        hold_timeout: Duration,
    ) -> Self {
        let (policy_revocation_tx, _) = watch::channel(0);
        Self {
            guard,
            entitlement,
            local_device_id,
            backend,
            writer_leases: Arc::new(WriterLeaseTable::new()),
            concurrency: Arc::new(Semaphore::new(max_streams.max(1))),
            streams: Arc::new(Mutex::new(HashMap::new())),
            policy_revocation_tx,
            policy_revocation_seq: AtomicU64::new(0),
            active_hosted_session_epoch: AtomicU64::new(0),
            hold_timeout: RwLock::new(hold_timeout),
        }
    }

    pub fn set_hold_timeout(&self, timeout: Duration) {
        if let Ok(mut g) = self.hold_timeout.write() {
            *g = timeout;
        }
    }

    pub fn set_active_hosted_session_epoch(&self, epoch: u64) {
        self.active_hosted_session_epoch
            .store(epoch, Ordering::Release);
        self.notify_policy_change();
    }

    pub fn notify_policy_change(&self) {
        let seq = self.policy_revocation_seq.fetch_add(1, Ordering::AcqRel) + 1;
        let _ = self.policy_revocation_tx.send(seq);
    }

    pub fn active_stream_count(&self) -> usize {
        self.streams.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn has_writer_lease(&self, terminal_id: &str) -> bool {
        self.writer_leases.has_lease(terminal_id)
    }

    /// Non-blocking dispatcher entry point called from WSS, IPC, or P2P loops.
    ///
    /// Never awaits Tier-3 human approval or PTY I/O on the caller task.
    pub fn handle_inbound_frame(
        self: &Arc<Self>,
        frame: PtyAttachFrameV2,
        authority: IngressAuthority,
        trusted_caller_principal: String,
        out_tx: mpsc::Sender<ControlFrameV2>,
        session_alive_rx: watch::Receiver<bool>,
    ) {
        self.handle_inbound_frame_with_origin(
            frame,
            authority,
            trusted_caller_principal,
            "legacy_in_process".to_owned(),
            out_tx,
            session_alive_rx,
        );
    }

    /// Non-blocking dispatcher entry point binding each stream to a 4-tuple
    /// `(origin_conn_id, trusted_caller_principal, authority, client_attach_id)`.
    pub fn handle_inbound_frame_with_origin(
        self: &Arc<Self>,
        frame: PtyAttachFrameV2,
        authority: IngressAuthority,
        trusted_caller_principal: String,
        origin_conn_id: String,
        out_tx: mpsc::Sender<ControlFrameV2>,
        session_alive_rx: watch::Receiver<bool>,
    ) {
        if let Err(err) = frame.validate() {
            let _ = out_tx.try_send(closed_frame(
                frame.attach_id().to_owned(),
                err.code.as_str(),
                err.message,
            ));
            return;
        }

        match frame {
            PtyAttachFrameV2::Open {
                attach_id,
                request_id,
                device_id,
                terminal_id,
                rw_mode,
                cols,
                rows,
                output_window_bytes,
                input_window_bytes,
                caller_principal,
                ..
            } => {
                if authority.is_hosted_cloud() && device_id != self.local_device_id {
                    let _ = out_tx.try_send(closed_frame(
                        attach_id,
                        "hosted_secondary_hop_forbidden",
                        "hosted cloud PTY attach cannot forward to a secondary device",
                    ));
                    return;
                }

                let Ok(permit) = self.concurrency.clone().try_acquire_owned() else {
                    let _ = out_tx.try_send(closed_frame(
                        attach_id,
                        "attach_capacity_exceeded",
                        "maximum concurrent PTY attach streams reached",
                    ));
                    return;
                };

                let (control_tx, control_rx) = mpsc::channel(PTY_CONTROL_QUEUE_CAP);
                let (data_tx, data_rx) = mpsc::channel(PTY_DATA_QUEUE_CAP);
                let (cancel_tx, cancel_rx) = watch::channel(false);
                let phase_approved = Arc::new(AtomicBool::new(false));
                let effective_principal = if trusted_caller_principal.trim().is_empty() {
                    caller_principal
                } else {
                    trusted_caller_principal
                };

                {
                    let mut guard = self.streams.lock().unwrap_or_else(|e| e.into_inner());
                    if guard.contains_key(&attach_id) {
                        let _ = out_tx.try_send(closed_frame(
                            attach_id,
                            "duplicate_attach_id",
                            "attach_id is already active",
                        ));
                        return;
                    }
                    guard.insert(
                        attach_id.clone(),
                        ActiveStreamHandle {
                            control_tx,
                            data_tx,
                            cancel_tx,
                            phase_approved: Arc::clone(&phase_approved),
                            origin: StreamOriginBinding {
                                origin_conn_id,
                                trusted_caller_principal: effective_principal.clone(),
                                authority: authority.clone(),
                                client_attach_id: attach_id.clone(),
                            },
                        },
                    );
                }

                let reg_guard = StreamRegistrationGuard {
                    attach_id: attach_id.clone(),
                    streams: Arc::clone(&self.streams),
                    _permit: permit,
                };

                let mgr = Arc::clone(self);
                tokio::spawn(async move {
                    let _reg_guard = reg_guard;
                    mgr.run_attach_lifecycle(
                        OpenParams {
                            attach_id,
                            request_id,
                            device_id,
                            terminal_id,
                            rw_mode,
                            cols,
                            rows,
                            output_window_bytes,
                            input_window_bytes,
                            caller_principal: effective_principal,
                        },
                        authority,
                        phase_approved,
                        out_tx,
                        session_alive_rx,
                        control_rx,
                        data_rx,
                        cancel_rx,
                    )
                    .await;
                });
            }
            PtyAttachFrameV2::Data { ref attach_id, .. } => {
                let target = {
                    let guard = self.streams.lock().unwrap_or_else(|e| e.into_inner());
                    guard.get(attach_id).map(|h| {
                        let origin_ok = h.origin.origin_conn_id == origin_conn_id
                            && (trusted_caller_principal.trim().is_empty()
                                || h.origin.trusted_caller_principal == trusted_caller_principal)
                            && h.origin.authority == authority
                            && h.origin.client_attach_id == *attach_id;
                        (
                            origin_ok,
                            h.phase_approved.load(Ordering::Acquire),
                            h.data_tx.clone(),
                            h.cancel_tx.clone(),
                        )
                    })
                };
                if let Some((origin_ok, approved, data_tx, cancel_tx)) = target {
                    if !origin_ok {
                        let _ = out_tx.try_send(closed_frame(
                            attach_id.clone(),
                            "origin_mismatch",
                            "pty attach stream origin mismatch",
                        ));
                        return;
                    }
                    if !approved {
                        let _ = cancel_tx.send(true);
                        let _ = out_tx.try_send(closed_frame(
                            attach_id.clone(),
                            "input_before_open",
                            "cannot send PTY input before stream is Opened",
                        ));
                        return;
                    }
                    if data_tx.try_send(frame).is_err() {
                        let _ = cancel_tx.send(true);
                    }
                } else {
                    let _ = out_tx.try_send(closed_frame(
                        attach_id.clone(),
                        "unknown_attach_id",
                        "no active PTY attach stream for attach_id",
                    ));
                }
            }
            PtyAttachFrameV2::Detach { ref attach_id, .. }
            | PtyAttachFrameV2::Closed { ref attach_id, .. } => {
                let target = {
                    let guard = self.streams.lock().unwrap_or_else(|e| e.into_inner());
                    guard.get(attach_id).map(|h| {
                        let origin_ok = h.origin.origin_conn_id == origin_conn_id
                            && (trusted_caller_principal.trim().is_empty()
                                || h.origin.trusted_caller_principal == trusted_caller_principal)
                            && h.origin.authority == authority
                            && h.origin.client_attach_id == *attach_id;
                        (origin_ok, h.control_tx.clone(), h.cancel_tx.clone())
                    })
                };
                if let Some((origin_ok, control_tx, cancel_tx)) = target {
                    if !origin_ok {
                        let _ = out_tx.try_send(closed_frame(
                            attach_id.clone(),
                            "origin_mismatch",
                            "pty attach stream origin mismatch",
                        ));
                        return;
                    }
                    if control_tx.try_send(frame).is_err() {
                        let _ = cancel_tx.send(true);
                    }
                }
            }
            PtyAttachFrameV2::Credit { ref attach_id, .. }
            | PtyAttachFrameV2::Resize { ref attach_id, .. }
            | PtyAttachFrameV2::Eof { ref attach_id, .. } => {
                let target = {
                    let guard = self.streams.lock().unwrap_or_else(|e| e.into_inner());
                    guard.get(attach_id).map(|h| {
                        let origin_ok = h.origin.origin_conn_id == origin_conn_id
                            && (trusted_caller_principal.trim().is_empty()
                                || h.origin.trusted_caller_principal == trusted_caller_principal)
                            && h.origin.authority == authority
                            && h.origin.client_attach_id == *attach_id;
                        (origin_ok, h.control_tx.clone(), h.cancel_tx.clone())
                    })
                };
                if let Some((origin_ok, control_tx, cancel_tx)) = target {
                    if !origin_ok {
                        let _ = out_tx.try_send(closed_frame(
                            attach_id.clone(),
                            "origin_mismatch",
                            "pty attach stream origin mismatch",
                        ));
                        return;
                    }
                    if control_tx.try_send(frame).is_err() {
                        let _ = cancel_tx.send(true);
                    }
                } else {
                    let _ = out_tx.try_send(closed_frame(
                        attach_id.clone(),
                        "unknown_attach_id",
                        "no active PTY attach stream for attach_id",
                    ));
                }
            }
            PtyAttachFrameV2::Opened { attach_id, .. } => {
                let _ = out_tx.try_send(closed_frame(
                    attach_id,
                    "invalid_frame_direction",
                    "host responder does not accept inbound Opened frames",
                ));
            }
        }
    }

    fn validate_live_authority(
        &self,
        authority: &IngressAuthority,
        device_id: &str,
        session_alive_rx: &watch::Receiver<bool>,
        is_post_approval_or_active: bool,
        now_unix: u64,
    ) -> Result<(), (&'static str, String)> {
        if !*session_alive_rx.borrow() {
            return Err((
                "transport_disconnected",
                "transport session closed".to_owned(),
            ));
        }
        if self.guard.kill_switch.is_engaged() {
            return Err((
                "kill_switch_engaged",
                "mmmux kill switch is engaged".to_owned(),
            ));
        }
        if let IngressAuthority::HostedCloudRelay {
            tenant_id,
            session_epoch,
        } = authority
        {
            if device_id != self.local_device_id {
                return Err((
                    "hosted_secondary_hop_forbidden",
                    "hosted cloud PTY attach cannot forward to a secondary device".to_owned(),
                ));
            }
            let active_epoch = self.active_hosted_session_epoch.load(Ordering::Acquire);
            if active_epoch != 0 && active_epoch != *session_epoch {
                return Err((
                    "session_epoch_mismatch",
                    "hosted session epoch is no longer active".to_owned(),
                ));
            }
            let ticket = self
                .entitlement
                .read()
                .map_err(|_| {
                    (
                        "entitlement_unavailable",
                        "entitlement lock poisoned".to_owned(),
                    )
                })?
                .clone();
            if !ticket.is_active_at(now_unix) {
                return Err((
                    "entitlement_expired",
                    "hosted entitlement ticket expired".to_owned(),
                ));
            }
            if ticket.tenant_id != *tenant_id || !ticket.has_capability(Capability::ExecCmd) {
                let code = if is_post_approval_or_active {
                    "tier_downgraded"
                } else {
                    "upgrade_required_for_write_and_exec"
                };
                return Err((
                    code,
                    "hosted PTY attach requires active ExecCmd entitlement".to_owned(),
                ));
            }
        }
        Ok(())
    }

    /// Verify PTY attach capability & authority, returning an unforgeable [`VerifiedPtyCapability`].
    pub fn verify_pty_capability(
        &self,
        authority: &IngressAuthority,
        device_id: &str,
        session_alive_rx: &watch::Receiver<bool>,
        is_post_approval_or_active: bool,
        now_unix: u64,
    ) -> Result<VerifiedPtyCapability, (&'static str, String)> {
        self.validate_live_authority(
            authority,
            device_id,
            session_alive_rx,
            is_post_approval_or_active,
            now_unix,
        )?;
        Ok(VerifiedPtyCapability { _private: () })
    }

    fn hosted_ticket_exp_deadline(
        &self,
        authority: &IngressAuthority,
    ) -> Option<tokio::time::Instant> {
        if !authority.is_hosted_cloud() {
            return None;
        }
        let exp = self.entitlement.read().ok().map(|t| t.exp)?;
        let rem_secs = exp.saturating_sub(unix_now());
        Some(tokio::time::Instant::now() + Duration::from_secs(rem_secs))
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_attach_lifecycle(
        self: Arc<Self>,
        params: OpenParams,
        authority: IngressAuthority,
        phase_approved: Arc<AtomicBool>,
        out_tx: mpsc::Sender<ControlFrameV2>,
        mut session_alive_rx: watch::Receiver<bool>,
        mut control_rx: mpsc::Receiver<PtyAttachFrameV2>,
        mut data_rx: mpsc::Receiver<PtyAttachFrameV2>,
        mut cancel_rx: watch::Receiver<bool>,
    ) {
        let mut kill_rx = self.guard.kill_switch.subscribe();
        let mut policy_rx = self.policy_revocation_tx.subscribe();

        // Phase 1: pre-approval live authority & terminal existence + generation pin.
        let _pre_cap = match self.verify_pty_capability(
            &authority,
            &params.device_id,
            &session_alive_rx,
            false,
            unix_now(),
        ) {
            Ok(cap) => cap,
            Err((code, reason)) => {
                let _ = out_tx
                    .send(closed_frame(params.attach_id, code, reason))
                    .await;
                return;
            }
        };

        let expected_terminal_generation =
            match self.backend.terminal_generation(&params.terminal_id) {
                Ok(g) => g.max(1),
                Err(err) => {
                    let _ = out_tx
                        .send(closed_frame(params.attach_id, "terminal_not_found", err))
                        .await;
                    return;
                }
            };

        // PendingApproval: DO NOT hold writer lease while awaiting human approval.
        let hold_timeout = self
            .hold_timeout
            .read()
            .map(|g| *g)
            .unwrap_or(DEFAULT_APPROVAL_HOLD_TIMEOUT);
        let approval_args = json!({
            "attach_id": params.attach_id,
            "terminal_id": params.terminal_id,
            "device_id": params.device_id,
            "rw_mode": params.rw_mode,
        });
        let out_tx_hold = out_tx.clone();
        let req_id_hold = params.request_id.clone();

        let approval_fut = self.guard.tier3.request_approval_with_hook(
            &params.caller_principal,
            &params.device_id,
            "pty_attach",
            &approval_args,
            unix_now(),
            hold_timeout,
            move |approval_id, expires_in_sec| {
                let _ = out_tx_hold.try_send(ControlFrameV2::ApprovalHoldV2(ApprovalHoldV2 {
                    protocol_version: PROTOCOL_VERSION_V2,
                    request_id: req_id_hold,
                    approval_id,
                    expires_in_sec: expires_in_sec.clamp(1, 3600) as u32,
                }));
            },
        );
        tokio::pin!(approval_fut);

        let hosted_exp_deadline = self.hosted_ticket_exp_deadline(&authority);
        let approval_outcome = loop {
            tokio::select! {
                res = &mut approval_fut => {
                    break res;
                }
                () = async {
                    match hosted_exp_deadline {
                        Some(d) => tokio::time::sleep_until(d).await,
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    let _ = out_tx.send(closed_frame(
                        params.attach_id,
                        "entitlement_expired",
                        "hosted entitlement ticket expired during approval hold",
                    )).await;
                    return;
                }
                changed = kill_rx.changed() => {
                    if changed.is_ok() && self.guard.kill_switch.is_engaged() {
                        let _ = out_tx.send(closed_frame(
                            params.attach_id,
                            "kill_switch_engaged",
                            "mmmux kill switch engaged during approval hold",
                        )).await;
                        return;
                    }
                }
                changed = policy_rx.changed() => {
                    if changed.is_ok()
                        && let Err((code, reason)) = self.validate_live_authority(
                            &authority,
                            &params.device_id,
                            &session_alive_rx,
                            true,
                            unix_now(),
                        )
                    {
                        let _ = out_tx.send(closed_frame(params.attach_id, code, reason)).await;
                        return;
                    }
                }
                changed = cancel_rx.changed() => {
                    if changed.is_ok() && *cancel_rx.borrow() {
                        let _ = out_tx.send(closed_frame(
                            params.attach_id,
                            "detached",
                            "attach cancelled during approval hold",
                        )).await;
                        return;
                    }
                }
                changed = session_alive_rx.changed() => {
                    if changed.is_err() || !*session_alive_rx.borrow() {
                        return;
                    }
                }
                maybe_ctrl = control_rx.recv() => {
                    match maybe_ctrl {
                        Some(PtyAttachFrameV2::Detach { .. } | PtyAttachFrameV2::Closed { .. }) | None => {
                            let _ = out_tx.send(closed_frame(
                                params.attach_id,
                                "detached",
                                "client detached during approval hold",
                            )).await;
                            return;
                        }
                        Some(_) => {}
                    }
                }
            }
        };

        match approval_outcome {
            Ok(GuardOutcome::ApprovedInTurn { .. } | GuardOutcome::AllowedViaSingleUseGrant) => {}
            Ok(GuardOutcome::DeniedByUser) => {
                let _ = out_tx
                    .send(closed_frame(
                        params.attach_id,
                        "denied_by_user",
                        "pty attach denied by user",
                    ))
                    .await;
                return;
            }
            Ok(GuardOutcome::ApprovalPending { approval_id, .. }) => {
                let _ = out_tx
                    .send(closed_frame(
                        params.attach_id,
                        "approval_timeout",
                        format!("approval_pending:{approval_id}"),
                    ))
                    .await;
                return;
            }
            Ok(_) => {
                let _ = out_tx
                    .send(closed_frame(
                        params.attach_id,
                        "approval_rejected",
                        "pty attach not approved",
                    ))
                    .await;
                return;
            }
            Err(err) => {
                let _ = out_tx
                    .send(closed_frame(params.attach_id, "guard_error", err))
                    .await;
                return;
            }
        }

        // Phase 2: post-approval live authority revalidation BEFORE Open & writer lease acquisition.
        if let Err((code, reason)) = self.validate_live_authority(
            &authority,
            &params.device_id,
            &session_alive_rx,
            true,
            unix_now(),
        ) {
            let _ = out_tx
                .send(closed_frame(params.attach_id, code, reason))
                .await;
            return;
        }
        if *cancel_rx.borrow() {
            let _ = out_tx
                .send(closed_frame(
                    params.attach_id,
                    "detached",
                    "attach cancelled before open",
                ))
                .await;
            return;
        }

        let handle = match self.backend.open_session(PtyOpenSpec {
            terminal_id: params.terminal_id.clone(),
            cols: params.cols,
            rows: params.rows,
            rw_mode: params.rw_mode,
        }) {
            Ok(h) => h,
            Err(err) => {
                let _ = out_tx
                    .send(closed_frame(params.attach_id, "terminal_open_failed", err))
                    .await;
                return;
            }
        };

        let terminal_generation = handle.terminal_generation().max(1);
        if terminal_generation != expected_terminal_generation {
            handle.detach();
            let _ = out_tx
                .send(closed_frame(
                    params.attach_id,
                    "terminal_generation_mismatch",
                    "terminal restarted during approval hold",
                ))
                .await;
            return;
        }
        let writer_lease = if params.rw_mode == PtyAttachMode::ReadWrite {
            let Some(lease) = self.writer_leases.try_acquire(
                &params.terminal_id,
                &params.attach_id,
                terminal_generation,
            ) else {
                handle.detach();
                let _ = out_tx
                    .send(closed_frame(
                        params.attach_id,
                        "attach_writer_busy",
                        "terminal already has an active ReadWrite attach writer",
                    ))
                    .await;
                return;
            };
            if !lease.verify_live(handle.terminal_generation().max(1)) {
                handle.detach();
                drop(lease);
                let _ = out_tx
                    .send(closed_frame(
                        params.attach_id,
                        "writer_lease_fenced",
                        "writer lease generation mismatch after acquire",
                    ))
                    .await;
                return;
            }
            Some(lease)
        } else {
            None
        };

        let eff_output_window = params
            .output_window_bytes
            .clamp(1, PTY_OUTPUT_MAX_WINDOW_BYTES);
        let eff_input_window = params.input_window_bytes.clamp(1, PTY_INPUT_WINDOW_BYTES);
        let mut output_window =
            match CreditWindow::new(eff_output_window, PTY_OUTPUT_MAX_FRAME_BYTES) {
                Ok(w) => w,
                Err(err) => {
                    handle.detach();
                    drop(writer_lease);
                    let _ = out_tx
                        .send(closed_frame(
                            params.attach_id,
                            err.code.as_str(),
                            err.message,
                        ))
                        .await;
                    return;
                }
            };
        let mut input_window = match CreditWindow::new(eff_input_window, PTY_INPUT_MAX_FRAME_BYTES)
        {
            Ok(w) => w,
            Err(err) => {
                handle.detach();
                drop(writer_lease);
                let _ = out_tx
                    .send(closed_frame(
                        params.attach_id,
                        err.code.as_str(),
                        err.message,
                    ))
                    .await;
                return;
            }
        };

        if out_tx
            .send(ControlFrameV2::PtyAttachV2(PtyAttachFrameV2::Opened {
                protocol_version: PROTOCOL_VERSION_V2,
                attach_id: params.attach_id.clone(),
                terminal_id: params.terminal_id.clone(),
                rw_mode: params.rw_mode,
                output_window_bytes: eff_output_window,
                input_window_bytes: eff_input_window,
                writer_lease_granted: writer_lease.is_some(),
                terminal_generation,
            }))
            .await
            .is_err()
        {
            handle.detach();
            drop(writer_lease);
            return;
        }
        phase_approved.store(true, Ordering::Release);

        let mut input_eof_received = false;
        let mut close_code: String = "detached".to_owned();
        let mut close_reason: String = "attach stream closed".to_owned();
        let mut send_closed_frame = true;

        loop {
            let max_read =
                (output_window.available_bytes() as usize).min(PTY_OUTPUT_MAX_FRAME_BYTES);
            let read_allowed = max_read > 0;

            tokio::select! {
                read_res = handle.read_output(max_read), if read_allowed => {
                    match read_res {
                        Ok(PtyReadOutcome::Data(chunk)) => {
                            if chunk.is_empty() {
                                continue;
                            }
                            let offset = output_window.sent_bytes();
                            if let Err(err) = output_window.record_send(offset, chunk.len()) {
                                close_code = err.code.as_str().to_owned();
                                close_reason = err.message;
                                break;
                            }
                            let frame = ControlFrameV2::PtyAttachV2(PtyAttachFrameV2::Data {
                                protocol_version: PROTOCOL_VERSION_V2,
                                attach_id: params.attach_id.clone(),
                                direction: PtyStreamDirection::Output,
                                offset,
                                data_b64: STANDARD.encode(&chunk),
                            });
                            if tokio::time::timeout(Duration::from_secs(5), out_tx.send(frame))
                                .await
                                .is_err()
                            {
                                send_closed_frame = false;
                                break;
                            }
                        }
                        Ok(PtyReadOutcome::Eof) => {
                            let _ = out_tx.send(ControlFrameV2::PtyAttachV2(PtyAttachFrameV2::Eof {
                                protocol_version: PROTOCOL_VERSION_V2,
                                attach_id: params.attach_id.clone(),
                                direction: PtyStreamDirection::Output,
                            })).await;
                            close_code = "terminal_eof".to_owned();
                            close_reason = "terminal output reached EOF".to_owned();
                            break;
                        }
                        Err(err) => {
                            close_code = "terminal_read_error".to_owned();
                            close_reason = err;
                            break;
                        }
                    }
                }
                maybe_data = data_rx.recv() => {
                    let Some(frame) = maybe_data else {
                        break;
                    };
                    if let Err((code, reason, send_closed)) = process_inbound_input_frame(
                        &frame,
                        &params.attach_id,
                        params.rw_mode,
                        input_eof_received,
                        writer_lease.as_ref(),
                        handle.as_ref(),
                        &mut input_window,
                        &out_tx,
                    )
                    .await
                    {
                        close_code = code;
                        close_reason = reason;
                        send_closed_frame = send_closed;
                        break;
                    }
                }
                maybe_ctrl = control_rx.recv() => {
                    let Some(ctrl) = maybe_ctrl else {
                        break;
                    };
                    match ctrl {
                        PtyAttachFrameV2::Credit { direction, consumed_bytes, .. } => {
                            if direction != PtyStreamDirection::Output {
                                close_code = "invalid_field".to_owned();
                                close_reason = "inbound Credit must reference output direction".to_owned();
                                break;
                            }
                            if let Err(err) = output_window.advance_credit(consumed_bytes) {
                                close_code = err.code.as_str().to_owned();
                                close_reason = err.message;
                                break;
                            }
                        }
                        PtyAttachFrameV2::Resize { cols, rows, .. } => {
                            if params.rw_mode != PtyAttachMode::ReadWrite {
                                close_code = "read_only_attach".to_owned();
                                close_reason = "cannot resize on a read_only attach".to_owned();
                                break;
                            }
                            if !writer_lease
                                .as_ref()
                                .is_some_and(|l| l.verify_live(handle.terminal_generation()))
                            {
                                close_code = "writer_lease_fenced".to_owned();
                                close_reason = "writer lease generation mismatch".to_owned();
                                break;
                            }
                            if let Err(err) = handle.resize(cols, rows) {
                                close_code = "terminal_resize_error".to_owned();
                                close_reason = err;
                                break;
                            }
                        }
                        PtyAttachFrameV2::Eof { direction, .. } => {
                            if direction != PtyStreamDirection::Input {
                                close_code = "invalid_field".to_owned();
                                close_reason = "inbound Eof must reference input direction".to_owned();
                                break;
                            }
                            if params.rw_mode != PtyAttachMode::ReadWrite {
                                close_code = "read_only_attach".to_owned();
                                close_reason = "cannot send Eof(Input) on a read_only attach".to_owned();
                                break;
                            }
                            let mut drain_failed = false;
                            while let Ok(pending_frame) = data_rx.try_recv() {
                                if let Err((code, reason, send_closed)) = process_inbound_input_frame(
                                    &pending_frame,
                                    &params.attach_id,
                                    params.rw_mode,
                                    input_eof_received,
                                    writer_lease.as_ref(),
                                    handle.as_ref(),
                                    &mut input_window,
                                    &out_tx,
                                )
                                .await
                                {
                                    close_code = code;
                                    close_reason = reason;
                                    send_closed_frame = send_closed;
                                    drain_failed = true;
                                    break;
                                }
                            }
                            if drain_failed {
                                break;
                            }
                            if !writer_lease
                                .as_ref()
                                .is_some_and(|l| l.verify_live(handle.terminal_generation()))
                            {
                                close_code = "writer_lease_fenced".to_owned();
                                close_reason = "writer lease generation mismatch".to_owned();
                                break;
                            }
                            input_eof_received = true;
                            if let Err(err) = handle.close_input_eof() {
                                close_code = "terminal_eof_error".to_owned();
                                close_reason = err;
                                break;
                            }
                        }
                        PtyAttachFrameV2::Detach { .. } | PtyAttachFrameV2::Closed { .. } => {
                            let mut drain_failed = false;
                            while let Ok(pending_frame) = data_rx.try_recv() {
                                if let Err((code, reason, send_closed)) = process_inbound_input_frame(
                                    &pending_frame,
                                    &params.attach_id,
                                    params.rw_mode,
                                    input_eof_received,
                                    writer_lease.as_ref(),
                                    handle.as_ref(),
                                    &mut input_window,
                                    &out_tx,
                                )
                                .await
                                {
                                    close_code = code;
                                    close_reason = reason;
                                    send_closed_frame = send_closed;
                                    drain_failed = true;
                                    break;
                                }
                            }
                            if drain_failed {
                                break;
                            }
                            if close_code == "detached" {
                                close_reason = "client detached".to_owned();
                            }
                            break;
                        }
                        _ => {}
                    }
                }
                () = async {
                    match hosted_exp_deadline {
                        Some(d) => tokio::time::sleep_until(d).await,
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    close_code = "entitlement_expired".to_owned();
                    close_reason = "hosted entitlement ticket expired".to_owned();
                    break;
                }
                changed = kill_rx.changed() => {
                    if changed.is_ok() && self.guard.kill_switch.is_engaged() {
                        close_code = "kill_switch_engaged".to_owned();
                        close_reason = "mmmux kill switch engaged".to_owned();
                        break;
                    }
                }
                changed = policy_rx.changed() => {
                    if changed.is_ok()
                        && let Err((code, reason)) = self.validate_live_authority(
                            &authority,
                            &params.device_id,
                            &session_alive_rx,
                            true,
                            unix_now(),
                        )
                    {
                        close_code = code.to_owned();
                        close_reason = reason;
                        break;
                    }
                }
                changed = cancel_rx.changed() => {
                    if changed.is_ok() && *cancel_rx.borrow() {
                        close_code = "detached".to_owned();
                        close_reason = "attach stream cancelled".to_owned();
                        break;
                    }
                }
                changed = session_alive_rx.changed() => {
                    if changed.is_err() || !*session_alive_rx.borrow() {
                        send_closed_frame = false;
                        break;
                    }
                }
            }
        }

        handle.detach();
        drop(writer_lease);
        if send_closed_frame && *session_alive_rx.borrow() {
            let _ = out_tx
                .send(closed_frame(params.attach_id, &close_code, close_reason))
                .await;
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn process_inbound_input_frame(
    frame: &PtyAttachFrameV2,
    attach_id: &str,
    rw_mode: PtyAttachMode,
    input_eof_received: bool,
    writer_lease: Option<&PtyWriterLeaseGuard>,
    handle: &dyn PtyTerminalHandle,
    input_window: &mut CreditWindow,
    out_tx: &mpsc::Sender<ControlFrameV2>,
) -> Result<(), (String, String, bool)> {
    let PtyAttachFrameV2::Data {
        direction, offset, ..
    } = frame
    else {
        return Ok(());
    };
    if *direction != PtyStreamDirection::Input {
        return Err((
            "invalid_field".to_owned(),
            "inbound Data frame must use input direction".to_owned(),
            true,
        ));
    }
    if rw_mode != PtyAttachMode::ReadWrite {
        return Err((
            "read_only_attach".to_owned(),
            "cannot write input on a read_only attach".to_owned(),
            true,
        ));
    }
    if input_eof_received {
        return Err((
            "input_after_eof".to_owned(),
            "input received after Eof(Input)".to_owned(),
            true,
        ));
    }
    let Some(lease) = writer_lease else {
        return Err((
            "writer_lease_fenced".to_owned(),
            "missing writer lease".to_owned(),
            true,
        ));
    };
    if !lease.verify_live(handle.terminal_generation()) {
        return Err((
            "writer_lease_fenced".to_owned(),
            "writer lease generation mismatch".to_owned(),
            true,
        ));
    }
    let bytes = frame
        .decode_data_bytes()
        .map_err(|err| (err.code.as_str().to_owned(), err.message, true))?;
    input_window
        .record_send(*offset, bytes.len())
        .map_err(|err| (err.code.as_str().to_owned(), err.message, true))?;
    handle
        .write_input(&bytes)
        .map_err(|err| ("terminal_write_error".to_owned(), err, true))?;
    let consumed = input_window.sent_bytes();
    input_window
        .advance_credit(consumed)
        .map_err(|err| (err.code.as_str().to_owned(), err.message, true))?;
    let credit_frame = ControlFrameV2::PtyAttachV2(PtyAttachFrameV2::Credit {
        protocol_version: PROTOCOL_VERSION_V2,
        attach_id: attach_id.to_owned(),
        direction: PtyStreamDirection::Input,
        consumed_bytes: consumed,
    });
    if out_tx.send(credit_frame).await.is_err() {
        return Err((
            "detached".to_owned(),
            "outbound channel closed".to_owned(),
            false,
        ));
    }
    Ok(())
}

struct OpenParams {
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
}

fn closed_frame(
    attach_id: String,
    code: impl Into<String>,
    reason: impl Into<String>,
) -> ControlFrameV2 {
    ControlFrameV2::PtyAttachV2(PtyAttachFrameV2::Closed {
        protocol_version: PROTOCOL_VERSION_V2,
        attach_id,
        code: code.into(),
        reason: reason.into(),
    })
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
