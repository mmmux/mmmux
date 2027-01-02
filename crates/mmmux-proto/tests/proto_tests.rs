use ed25519_dalek::SigningKey;
use mmmux_proto::authz::{
    AuthzDecision, authorize_tool_entitlement, required_capabilities_for_tool,
    required_capability_for_tool,
};
use mmmux_proto::entitlement::{
    Capability, EntitlementKeyring, EntitlementTicket, PlanTier, sign_ticket, verify_ticket,
};
use mmmux_proto::frames::{
    ConnectMode, ControlFrameV2, HelloV2, P2pSignalV2, PROTOCOL_VERSION_V2, ProtoErrorCode,
    decode_frame, encode_frame,
};
use serde_json::json;

fn test_signing_key() -> SigningKey {
    SigningKey::from_bytes(&[7u8; 32])
}

fn sample_ticket(tier: PlanTier, caps: Vec<Capability>) -> EntitlementTicket {
    EntitlementTicket {
        v: 1,
        kid: "ed25519:prod_kid_2026_01".to_owned(),
        jti: "ent_01TEST".to_owned(),
        iss: "https://app.mmmux.com".to_owned(),
        tenant_id: "ten_01TEST".to_owned(),
        tier,
        max_devices: if tier == PlanTier::Pro { 10 } else { 1 },
        device_rank: 1,
        capabilities: caps,
        iat: 1_700_000_000,
        exp: 1_700_003_600,
        offline_grace_until: 1_700_086_400,
    }
}

#[test]
fn ed25519_ticket_sign_verify_and_tamper_rejection() {
    let sk = test_signing_key();
    let mut keyring = EntitlementKeyring::default();
    keyring
        .insert("ed25519:prod_kid_2026_01", sk.verifying_key())
        .expect("valid key");

    let ticket = sample_ticket(
        PlanTier::FreeStarter,
        EntitlementTicket::free_starter_capabilities(),
    );
    let env = sign_ticket(&ticket, &sk).expect("sign");

    let verified = verify_ticket(&env, &keyring, 1_700_000_100, false).expect("verify ok");
    assert_eq!(verified, ticket);

    // Expired without offline grace fails; with offline grace succeeds until offline_grace_until.
    let err = verify_ticket(&env, &keyring, 1_700_010_000, false).unwrap_err();
    assert_eq!(err.code, ProtoErrorCode::TicketExpired);
    let graced = verify_ticket(&env, &keyring, 1_700_010_000, true).expect("grace ok");
    assert_eq!(graced.tier, PlanTier::FreeStarter);

    // Tamper payload character -> SignatureInvalid.
    let (p, s) = env.split_once('.').unwrap();
    let mut tampered = p.as_bytes().to_vec();
    tampered[0] = if tampered[0] == b'A' { b'B' } else { b'A' };
    let bad_env = format!("{}.{}", String::from_utf8(tampered).unwrap(), s);
    let err = verify_ticket(&bad_env, &keyring, 1_700_000_100, false).unwrap_err();
    assert!(matches!(
        err.code,
        ProtoErrorCode::SignatureInvalid | ProtoErrorCode::InvalidEnvelope
    ));
}

#[test]
fn diy_mode_rejects_multi_device_and_p2p_signals() {
    let bad_hello = ControlFrameV2::HelloV2(HelloV2 {
        protocol_version: PROTOCOL_VERSION_V2,
        device_id: "dev_1".to_owned(),
        pubkey_ed25519: "pk_abc".to_owned(),
        client_version: "2.0.0".to_owned(),
        os_arch: "macos-aarch64".to_owned(),
        connect_mode: ConnectMode::DiyCloudflare,
        device_rank: 2,
        p2p_capabilities: vec![],
        cached_entitlement_jti: None,
    });
    let err = encode_frame(&bad_hello, ConnectMode::DiyCloudflare).unwrap_err();
    assert_eq!(err.code, ProtoErrorCode::DiySingleDeviceOnly);

    let p2p = ControlFrameV2::P2pSignalV2(P2pSignalV2 {
        protocol_version: PROTOCOL_VERSION_V2,
        tenant_id: "ten_1".to_owned(),
        from_device_id: "dev_1".to_owned(),
        to_device_id: "dev_2".to_owned(),
        candidate_endpoints: vec!["192.168.1.10:4000".to_owned()],
        noise_pubkey: "npk_1".to_owned(),
        derp_region: Some("na-1".to_owned()),
    });
    let err = encode_frame(&p2p, ConnectMode::DiyCloudflare).unwrap_err();
    assert_eq!(err.code, ProtoErrorCode::DiySingleDeviceOnly);

    let wire = encode_frame(&p2p, ConnectMode::ManagedCloud).expect("managed allows p2p");
    let decoded = decode_frame(&wire, ConnectMode::ManagedCloud).expect("decode ok");
    assert_eq!(decoded, p2p);
}

#[test]
fn dual_point_entitlement_matrix_for_consumer_and_pro_tools() {
    let free = sample_ticket(
        PlanTier::FreeStarter,
        EntitlementTicket::free_starter_capabilities(),
    );
    assert_eq!(
        authorize_tool_entitlement(&free, "list_computers", &json!({})),
        AuthzDecision::Allowed
    );
    assert_eq!(
        authorize_tool_entitlement(&free, "browse_files", &json!({})),
        AuthzDecision::Allowed
    );
    assert_eq!(
        authorize_tool_entitlement(&free, "read_files", &json!({})),
        AuthzDecision::Allowed
    );
    assert_eq!(
        authorize_tool_entitlement(&free, "mmmux_git", &json!({"action": "status"})),
        AuthzDecision::Allowed
    );
    assert_eq!(
        authorize_tool_entitlement(&free, "mmmux_call", &json!({"method": "mmmux.core.status"})),
        AuthzDecision::Allowed
    );

    // Free Starter blocks write/exec/dispatch_agent with structured upgrade payload.
    match authorize_tool_entitlement(&free, "write_file", &json!({})) {
        AuthzDecision::UpgradeRequired(p) => {
            assert_eq!(p.error_code, "upgrade_required_for_write_and_exec");
            assert!(p.retry_same_session_supported);
            assert_eq!(p.required_capability, Capability::WriteFs);
        }
        other => panic!("expected UpgradeRequired, got {other:?}"),
    }
    assert!(matches!(
        authorize_tool_entitlement(&free, "run_command", &json!({})),
        AuthzDecision::UpgradeRequired(_)
    ));
    assert!(matches!(
        authorize_tool_entitlement(&free, "dispatch_agent", &json!({})),
        AuthzDecision::UpgradeRequired(_)
    ));
    assert!(matches!(
        authorize_tool_entitlement(&free, "mmmux_git", &json!({"action": "commit"})),
        AuthzDecision::UpgradeRequired(_)
    ));
    assert!(matches!(
        authorize_tool_entitlement(
            &free,
            "mmmux_call",
            &json!({"method": "mmmux.terminal.run"})
        ),
        AuthzDecision::UpgradeRequired(_)
    ));

    // Personal unlocks write/exec/dispatch_agent.
    let personal = sample_ticket(
        PlanTier::Personal,
        EntitlementTicket::personal_capabilities(),
    );
    assert_eq!(
        authorize_tool_entitlement(&personal, "write_file", &json!({})),
        AuthzDecision::Allowed
    );
    assert_eq!(
        authorize_tool_entitlement(&personal, "run_command", &json!({})),
        AuthzDecision::Allowed
    );
    assert_eq!(
        authorize_tool_entitlement(&personal, "dispatch_agent", &json!({})),
        AuthzDecision::Allowed
    );
}

#[test]
fn skill_mutations_require_write_capability_on_free_tier() {
    let free = sample_ticket(
        PlanTier::FreeStarter,
        EntitlementTicket::free_starter_capabilities(),
    );
    assert_eq!(
        authorize_tool_entitlement(&free, "mmmux_skill", &json!({"action": "load"})),
        AuthzDecision::Allowed
    );
    assert!(matches!(
        authorize_tool_entitlement(&free, "mmmux_skill", &json!({"action": "save"})),
        AuthzDecision::UpgradeRequired(_)
    ));
    assert_eq!(
        authorize_tool_entitlement(&free, "mmmux_call", &json!({"method": "mmmux.skill.list"})),
        AuthzDecision::Allowed
    );
    assert!(matches!(
        authorize_tool_entitlement(&free, "mmmux_call", &json!({"method": "mmmux.skill.save"})),
        AuthzDecision::UpgradeRequired(_)
    ));
}

#[test]
fn pro18_exec_read_git_identity_and_unknown_tool_rejection() {
    let free = sample_ticket(
        PlanTier::FreeStarter,
        EntitlementTicket::free_starter_capabilities(),
    );
    let pro = sample_ticket(PlanTier::Pro, EntitlementTicket::pro_capabilities());

    // Read-only git identity & request status allowed on FreeStarter.
    assert_eq!(
        authorize_tool_entitlement(&free, "mmmux_git", &json!({"action": "identity"})),
        AuthzDecision::Allowed
    );
    assert_eq!(
        authorize_tool_entitlement(
            &free,
            "mmmux_call",
            &json!({"method": "mmmux.request.status"})
        ),
        AuthzDecision::Allowed
    );

    // mmmux_exec_read requires ExecCmd.
    assert!(matches!(
        authorize_tool_entitlement(&free, "mmmux_exec_read", &json!({})),
        AuthzDecision::UpgradeRequired(_)
    ));
    assert_eq!(
        authorize_tool_entitlement(&pro, "mmmux_exec_read", &json!({})),
        AuthzDecision::Allowed
    );

    // mmmux_inspect escalates capabilities based on include_tail_lines and include_git.
    assert_eq!(
        required_capabilities_for_tool("mmmux_inspect", &json!({})),
        Some(vec![Capability::InspectDevices])
    );
    assert_eq!(
        required_capability_for_tool("mmmux_inspect", &json!({ "include_tail_lines": 10 })),
        Some(Capability::ReadFs)
    );
    assert_eq!(
        required_capabilities_for_tool("mmmux_inspect", &json!({ "include_tail_lines": 10 })),
        Some(vec![Capability::ReadFs])
    );
    assert_eq!(
        required_capability_for_tool("mmmux_inspect", &json!({ "include_git": true })),
        Some(Capability::ReadGit)
    );
    assert_eq!(
        required_capabilities_for_tool(
            "mmmux_inspect",
            &json!({ "include_tail_lines": 10, "include_git": true })
        ),
        Some(vec![Capability::ReadFs, Capability::ReadGit])
    );
    let mut read_fs_only = free.clone();
    read_fs_only.capabilities = [Capability::InspectDevices, Capability::ReadFs]
        .into_iter()
        .collect();
    let mut read_git_only = free.clone();
    read_git_only.capabilities = [Capability::InspectDevices, Capability::ReadGit]
        .into_iter()
        .collect();
    assert_eq!(
        authorize_tool_entitlement(
            &read_fs_only,
            "mmmux_inspect",
            &json!({ "include_tail_lines": 5 })
        ),
        AuthzDecision::Allowed
    );
    assert!(matches!(
        authorize_tool_entitlement(
            &read_fs_only,
            "mmmux_inspect",
            &json!({ "include_tail_lines": 5, "include_git": true })
        ),
        AuthzDecision::UpgradeRequired(p) if p.required_capability == Capability::ReadGit
    ));
    assert_eq!(
        authorize_tool_entitlement(
            &read_git_only,
            "mmmux_inspect",
            &json!({ "include_git": true })
        ),
        AuthzDecision::Allowed
    );
    assert!(matches!(
        authorize_tool_entitlement(
            &read_git_only,
            "mmmux_inspect",
            &json!({ "include_tail_lines": 5, "include_git": true })
        ),
        AuthzDecision::UpgradeRequired(p) if p.required_capability == Capability::ReadFs
    ));
    assert_eq!(
        authorize_tool_entitlement(
            &pro,
            "mmmux_inspect",
            &json!({ "include_tail_lines": 5, "include_git": true })
        ),
        AuthzDecision::Allowed
    );

    // Unknown tool and unknown mmmux_call method fail closed with UnknownTool even on Pro.
    assert_eq!(
        authorize_tool_entitlement(&pro, "totally_unknown_tool", &json!({})),
        AuthzDecision::UnknownTool {
            tool_name: "totally_unknown_tool".to_owned()
        }
    );
    assert_eq!(
        authorize_tool_entitlement(&pro, "mmmux_call", &json!({"method": "unknown.method"})),
        AuthzDecision::UnknownTool {
            tool_name: "mmmux_call".to_owned()
        }
    );
}

#[test]
fn ingress_authority_standalone_free_vs_hosted_cloud_and_cross_hop_taint() {
    use mmmux_proto::authz::{IngressAuthority, authorize_tool_for_ingress};

    let free_ticket = EntitlementTicket {
        v: 1,
        kid: "k1".to_owned(),
        jti: "jti_free".to_owned(),
        iss: "https://app.mmmux.com".to_owned(),
        tenant_id: "ten_1".to_owned(),
        tier: PlanTier::FreeStarter,
        max_devices: 1,
        device_rank: 1,
        capabilities: EntitlementTicket::free_starter_capabilities(),
        iat: 100,
        exp: 200,
        offline_grace_until: 300,
    };

    // Standalone local, owner-paired direct peer, and DIY single-tenant Worker execute
    // read/write/exec 100% free offline with no EntitlementTicket while still failing closed
    // on unknown tools.
    for standalone in [
        IngressAuthority::LocalLoopbackOrIpc,
        IngressAuthority::OwnerPairedDirectPeer,
        IngressAuthority::DiySingleTenantWorker,
    ] {
        assert!(!standalone.requires_cloud_entitlement());
        assert!(standalone.allows_secondary_cross_device_hop());
        assert_eq!(
            authorize_tool_for_ingress(&standalone, None, "write_file", &json!({})),
            AuthzDecision::Allowed
        );
        assert_eq!(
            authorize_tool_for_ingress(&standalone, None, "run_command", &json!({})),
            AuthzDecision::Allowed
        );
        assert_eq!(
            authorize_tool_for_ingress(&standalone, None, "mmmux_exec_read", &json!({})),
            AuthzDecision::Allowed
        );
        assert_eq!(
            authorize_tool_for_ingress(&standalone, None, "unknown_tool_xyz", &json!({})),
            AuthzDecision::UnknownTool {
                tool_name: "unknown_tool_xyz".to_owned()
            }
        );
    }

    // HostedCloudRelay enforces EntitlementTicket (including ExecCmd for mmmux_exec_read)
    // and forbids secondary cross-device hops.
    let hosted = IngressAuthority::HostedCloudRelay {
        tenant_id: "ten_1".to_owned(),
        session_epoch: 7,
    };
    assert!(hosted.requires_cloud_entitlement());
    assert!(!hosted.allows_secondary_cross_device_hop());
    assert!(matches!(
        authorize_tool_for_ingress(&hosted, Some(&free_ticket), "write_file", &json!({})),
        AuthzDecision::UpgradeRequired(_)
    ));
    assert!(matches!(
        authorize_tool_for_ingress(&hosted, Some(&free_ticket), "mmmux_exec_read", &json!({})),
        AuthzDecision::UpgradeRequired(_)
    ));
    assert_eq!(
        authorize_tool_for_ingress(&hosted, Some(&free_ticket), "read_files", &json!({})),
        AuthzDecision::Allowed
    );

    // Cross-hop taint monotonicity: hosted_out = hosted_in || hop_is_hosted.
    assert_eq!(
        IngressAuthority::taint_cross_hop(&hosted, false, "ten_other", 99),
        hosted
    );
    assert!(
        IngressAuthority::taint_cross_hop(
            &IngressAuthority::OwnerPairedDirectPeer,
            true,
            "ten_hop",
            42
        )
        .is_hosted_cloud()
    );
    assert_eq!(
        IngressAuthority::taint_cross_hop(
            &IngressAuthority::OwnerPairedDirectPeer,
            false,
            "ten_hop",
            42
        ),
        IngressAuthority::OwnerPairedDirectPeer
    );
}

#[test]
fn pty_attach_v2_framing_and_credit_window_invariants() {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;
    use mmmux_proto::pty_attach::{
        CreditWindow, PTY_INPUT_MAX_FRAME_BYTES, PTY_INPUT_WINDOW_BYTES, PTY_MAX_RESIZE_DIM,
        PTY_OUTPUT_DEFAULT_WINDOW_BYTES, PTY_OUTPUT_MAX_FRAME_BYTES, PTY_OUTPUT_MAX_WINDOW_BYTES,
        PtyAttachFrameV2, PtyAttachMode, PtyStreamDirection,
    };

    let frames = vec![
        PtyAttachFrameV2::Open {
            protocol_version: PROTOCOL_VERSION_V2,
            attach_id: "att_1".to_owned(),
            request_id: "ptyreq_1".to_owned(),
            device_id: "dev_1".to_owned(),
            terminal_id: "term_1".to_owned(),
            rw_mode: PtyAttachMode::ReadWrite,
            cols: 120,
            rows: 40,
            output_window_bytes: PTY_OUTPUT_DEFAULT_WINDOW_BYTES,
            input_window_bytes: PTY_INPUT_WINDOW_BYTES,
            caller_principal: "user:u_alice".to_owned(),
        },
        PtyAttachFrameV2::Opened {
            protocol_version: PROTOCOL_VERSION_V2,
            attach_id: "att_1".to_owned(),
            terminal_id: "term_1".to_owned(),
            rw_mode: PtyAttachMode::ReadOnly,
            output_window_bytes: PTY_OUTPUT_MAX_WINDOW_BYTES,
            input_window_bytes: PTY_INPUT_WINDOW_BYTES,
            writer_lease_granted: false,
            terminal_generation: 3,
        },
        PtyAttachFrameV2::Data {
            protocol_version: PROTOCOL_VERSION_V2,
            attach_id: "att_1".to_owned(),
            direction: PtyStreamDirection::Output,
            offset: 0,
            data_b64: STANDARD.encode(b"hello world\n"),
        },
        PtyAttachFrameV2::Credit {
            protocol_version: PROTOCOL_VERSION_V2,
            attach_id: "att_1".to_owned(),
            direction: PtyStreamDirection::Input,
            consumed_bytes: 12,
        },
        PtyAttachFrameV2::Resize {
            protocol_version: PROTOCOL_VERSION_V2,
            attach_id: "att_1".to_owned(),
            cols: 160,
            rows: 50,
        },
        PtyAttachFrameV2::Detach {
            protocol_version: PROTOCOL_VERSION_V2,
            attach_id: "att_1".to_owned(),
        },
        PtyAttachFrameV2::Eof {
            protocol_version: PROTOCOL_VERSION_V2,
            attach_id: "att_1".to_owned(),
            direction: PtyStreamDirection::Input,
        },
        PtyAttachFrameV2::Closed {
            protocol_version: PROTOCOL_VERSION_V2,
            attach_id: "att_1".to_owned(),
            code: "detached".to_owned(),
            reason: "client detached".to_owned(),
        },
    ];

    for pty in frames {
        let frame = ControlFrameV2::PtyAttachV2(pty);
        for mode in [ConnectMode::ManagedCloud, ConnectMode::DiyCloudflare] {
            let encoded = encode_frame(&frame, mode).expect("encode pty frame");
            let decoded = decode_frame(&encoded, mode).expect("decode pty frame");
            assert_eq!(decoded, frame);
        }
    }

    // Unknown op / unknown direction rejected.
    let unknown_op =
        r#"{"kind":"pty_attach_v2","op":"exec_raw","protocol_version":2,"attach_id":"att_1"}"#;
    assert_eq!(
        decode_frame(unknown_op, ConnectMode::ManagedCloud)
            .unwrap_err()
            .code,
        ProtoErrorCode::InvalidField
    );
    let unknown_dir = r#"{"kind":"pty_attach_v2","op":"credit","protocol_version":2,"attach_id":"att_1","direction":"sideways","consumed_bytes":1}"#;
    assert_eq!(
        decode_frame(unknown_dir, ConnectMode::ManagedCloud)
            .unwrap_err()
            .code,
        ProtoErrorCode::InvalidField
    );

    // Invalid resize dimension (> PTY_MAX_RESIZE_DIM) and zero terminal_generation rejected.
    let bad_resize = ControlFrameV2::PtyAttachV2(PtyAttachFrameV2::Resize {
        protocol_version: PROTOCOL_VERSION_V2,
        attach_id: "att_1".to_owned(),
        cols: PTY_MAX_RESIZE_DIM + 1,
        rows: 24,
    });
    assert_eq!(
        bad_resize
            .validate(ConnectMode::ManagedCloud)
            .unwrap_err()
            .code,
        ProtoErrorCode::InvalidField
    );
    let bad_gen = ControlFrameV2::PtyAttachV2(PtyAttachFrameV2::Opened {
        protocol_version: PROTOCOL_VERSION_V2,
        attach_id: "att_1".to_owned(),
        terminal_id: "term_1".to_owned(),
        rw_mode: PtyAttachMode::ReadWrite,
        output_window_bytes: PTY_OUTPUT_DEFAULT_WINDOW_BYTES,
        input_window_bytes: PTY_INPUT_WINDOW_BYTES,
        writer_lease_granted: true,
        terminal_generation: 0,
    });
    assert_eq!(
        bad_gen
            .validate(ConnectMode::ManagedCloud)
            .unwrap_err()
            .code,
        ProtoErrorCode::InvalidField
    );

    // Empty payload & frame caps (4 KiB input / 64 KiB output).
    let empty_data = ControlFrameV2::PtyAttachV2(PtyAttachFrameV2::Data {
        protocol_version: PROTOCOL_VERSION_V2,
        attach_id: "att_1".to_owned(),
        direction: PtyStreamDirection::Input,
        offset: 0,
        data_b64: String::new(),
    });
    assert_eq!(
        empty_data
            .validate(ConnectMode::ManagedCloud)
            .unwrap_err()
            .code,
        ProtoErrorCode::FrameTooLarge
    );
    let too_big_in = ControlFrameV2::PtyAttachV2(PtyAttachFrameV2::Data {
        protocol_version: PROTOCOL_VERSION_V2,
        attach_id: "att_1".to_owned(),
        direction: PtyStreamDirection::Input,
        offset: 0,
        data_b64: STANDARD.encode(vec![b'x'; PTY_INPUT_MAX_FRAME_BYTES + 1]),
    });
    assert_eq!(
        too_big_in
            .validate(ConnectMode::ManagedCloud)
            .unwrap_err()
            .code,
        ProtoErrorCode::FrameTooLarge
    );
    let ok_out = ControlFrameV2::PtyAttachV2(PtyAttachFrameV2::Data {
        protocol_version: PROTOCOL_VERSION_V2,
        attach_id: "att_1".to_owned(),
        direction: PtyStreamDirection::Output,
        offset: 0,
        data_b64: STANDARD.encode(vec![b'y'; PTY_OUTPUT_MAX_FRAME_BYTES]),
    });
    assert!(ok_out.validate(ConnectMode::ManagedCloud).is_ok());
    let too_big_out = ControlFrameV2::PtyAttachV2(PtyAttachFrameV2::Data {
        protocol_version: PROTOCOL_VERSION_V2,
        attach_id: "att_1".to_owned(),
        direction: PtyStreamDirection::Output,
        offset: 0,
        data_b64: STANDARD.encode(vec![b'y'; PTY_OUTPUT_MAX_FRAME_BYTES + 1]),
    });
    assert_eq!(
        too_big_out
            .validate(ConnectMode::ManagedCloud)
            .unwrap_err()
            .code,
        ProtoErrorCode::FrameTooLarge
    );

    // CreditWindow enforces 0 <= sent - consumed <= window, monotonic offset, and overflow safety.
    let mut win = CreditWindow::new(8192, PTY_OUTPUT_MAX_FRAME_BYTES).unwrap();
    assert_eq!(win.record_send(0, 4096).unwrap(), 4096);
    assert_eq!(
        win.record_send(0, 1).unwrap_err().code,
        ProtoErrorCode::InvalidField
    );
    assert_eq!(win.record_send(4096, 4096).unwrap(), 8192);
    assert_eq!(win.available_bytes(), 0);
    assert_eq!(
        win.record_send(8192, 1).unwrap_err().code,
        ProtoErrorCode::CreditExceeded
    );
    assert_eq!(win.advance_credit(4096).unwrap(), 4096);
    assert_eq!(
        win.advance_credit(2048).unwrap_err().code,
        ProtoErrorCode::CreditExceeded
    );
    assert_eq!(
        win.advance_credit(9999).unwrap_err().code,
        ProtoErrorCode::CreditExceeded
    );
    assert_eq!(win.record_send(8192, 4096).unwrap(), 12288);
}

#[test]
fn entitlement_boundaries_iat_exp_grace_and_ingress_at() {
    use mmmux_proto::authz::{IngressAuthority, authorize_tool_for_ingress_at};

    let sk = test_signing_key();
    let mut keyring = EntitlementKeyring::default();
    keyring
        .insert("ed25519:prod_kid_2026_01", sk.verifying_key())
        .expect("valid key");

    let ticket = sample_ticket(
        PlanTier::Personal,
        EntitlementTicket::personal_capabilities(),
    );
    let env = sign_ticket(&ticket, &sk).expect("sign");

    // exp is exclusive: exp - 1 succeeds, exp fails without offline grace.
    assert!(verify_ticket(&env, &keyring, ticket.exp - 1, false).is_ok());
    assert_eq!(
        verify_ticket(&env, &keyring, ticket.exp, false)
            .unwrap_err()
            .code,
        ProtoErrorCode::TicketExpired
    );

    // offline_grace_until is exclusive: grace - 1 succeeds, grace fails even with grace enabled.
    assert!(verify_ticket(&env, &keyring, ticket.offline_grace_until - 1, true).is_ok());
    assert_eq!(
        verify_ticket(&env, &keyring, ticket.offline_grace_until, true)
            .unwrap_err()
            .code,
        ProtoErrorCode::TicketExpired
    );

    // iat <= now + 60 allowed, iat == now + 61 rejected.
    let now_at_iat_limit = ticket.iat - 60;
    assert!(verify_ticket(&env, &keyring, now_at_iat_limit, false).is_ok());
    assert!(ticket.is_active_at(now_at_iat_limit));
    assert_eq!(
        verify_ticket(&env, &keyring, ticket.iat - 61, false)
            .unwrap_err()
            .code,
        ProtoErrorCode::InvalidField
    );
    assert!(!ticket.is_active_at(ticket.iat - 61));

    // authorize_tool_for_ingress_at rejects expired ticket and unknown tools on HostedCloudRelay.
    let hosted = IngressAuthority::HostedCloudRelay {
        tenant_id: ticket.tenant_id.clone(),
        session_epoch: 1,
    };
    assert_eq!(
        authorize_tool_for_ingress_at(
            &hosted,
            Some(&ticket),
            "mmmux_fs_write",
            &json!({}),
            ticket.exp - 1,
        ),
        AuthzDecision::Allowed
    );
    assert!(matches!(
        authorize_tool_for_ingress_at(
            &hosted,
            Some(&ticket),
            "mmmux_fs_write",
            &json!({}),
            ticket.exp,
        ),
        AuthzDecision::UpgradeRequired(_)
    ));
    assert!(matches!(
        authorize_tool_for_ingress_at(
            &hosted,
            Some(&ticket),
            "unknown_tool",
            &json!({}),
            ticket.exp - 1,
        ),
        AuthzDecision::UnknownTool { .. }
    ));

    // Cross-hop taint keeps HostedCloudRelay.
    let tainted = IngressAuthority::taint_cross_hop(
        &IngressAuthority::LocalLoopbackOrIpc,
        true,
        &ticket.tenant_id,
        1,
    );
    assert_eq!(tainted, hosted);
}

#[test]
fn entitlement_is_active_at_and_authorize_tool_for_ingress_at_rejects_expired_hosted() {
    use mmmux_proto::authz::{IngressAuthority, authorize_tool_for_ingress_at};

    let pro = sample_ticket(PlanTier::Pro, EntitlementTicket::pro_capabilities());
    // iat = 1_700_000_000, exp = 1_700_003_600
    assert!(!pro.is_active_at(1_699_999_900));
    assert!(pro.is_active_at(1_699_999_950)); // within 60s clock skew
    assert!(pro.is_active_at(1_700_000_100));
    assert!(!pro.is_active_at(1_700_003_600)); // exact exp is expired
    assert!(!pro.is_active_at(1_700_005_000));

    let hosted = IngressAuthority::HostedCloudRelay {
        tenant_id: "ten_01TEST".to_owned(),
        session_epoch: 1,
    };
    assert_eq!(
        authorize_tool_for_ingress_at(
            &hosted,
            Some(&pro),
            "run_command",
            &json!({}),
            1_700_000_100
        ),
        AuthzDecision::Allowed
    );
    assert!(matches!(
        authorize_tool_for_ingress_at(
            &hosted,
            Some(&pro),
            "run_command",
            &json!({}),
            1_700_003_600
        ),
        AuthzDecision::UpgradeRequired(_)
    ));
}

#[test]
fn orchestration_contracts_and_canonical_mmmux_pro18_authz_parity() {
    use mmmux_proto::authz::required_capability_for_tool;
    use mmmux_proto::orchestration::{
        BackendAdapterKind, RunLifecycleState, WorkerDispatchContract,
    };

    assert_eq!(BackendAdapterKind::Herdr.as_str(), "hc");
    assert_eq!(
        serde_json::to_string(&BackendAdapterKind::Herdr).unwrap(),
        "\"hc\""
    );
    assert_eq!(
        serde_json::from_str::<BackendAdapterKind>("\"hc\"").unwrap(),
        BackendAdapterKind::Herdr
    );
    assert_eq!(
        serde_json::from_str::<BackendAdapterKind>("\"herdr\"").unwrap(),
        BackendAdapterKind::Herdr
    );
    assert_eq!(BackendAdapterKind::Rex.as_str(), "rex");
    assert_eq!(BackendAdapterKind::Tmux.as_str(), "tmux");
    assert_eq!(BackendAdapterKind::MmNative.as_str(), "mm_native");
    assert_eq!(
        serde_json::to_string(&BackendAdapterKind::MmNative).unwrap(),
        "\"mm_native\""
    );
    assert_eq!(
        serde_json::from_str::<BackendAdapterKind>("\"mm_native\"").unwrap(),
        BackendAdapterKind::MmNative
    );
    assert!(!RunLifecycleState::Active.is_terminal());
    assert!(!RunLifecycleState::Blocked.is_terminal());
    assert!(RunLifecycleState::Blocked.requires_human_or_gate());
    assert!(RunLifecycleState::Settled.is_terminal());
    assert!(RunLifecycleState::Ended.is_terminal());
    assert!(RunLifecycleState::Destroyed.is_terminal());

    let contract = WorkerDispatchContract {
        run_id: "run_1".to_owned(),
        task_id: "task_1".to_owned(),
        dispatch_id: "disp_1".to_owned(),
        turn_id: "turn_1".to_owned(),
        backend: BackendAdapterKind::Herdr,
        require_worker_done: true,
        structured_ask_enabled: true,
        prefer_final_excerpt: true,
    };
    assert!(contract.validate().is_ok());

    for (mm_tool, args, expected_cap) in [
        ("mmmux_devices", json!({}), Capability::InspectDevices),
        ("mmmux_fs_read", json!({}), Capability::ReadFs),
        ("mmmux_fs_write", json!({}), Capability::WriteFs),
        ("mmmux_exec", json!({}), Capability::ExecCmd),
        ("mmmux_prompt", json!({}), Capability::DispatchAgent),
        ("mmmux_tell", json!({}), Capability::DispatchAgent),
        ("mmmux_spawn", json!({}), Capability::DispatchAgent),
        ("mmmux_stop", json!({}), Capability::DispatchAgent),
        (
            "mmmux_git",
            json!({ "action": "diff" }),
            Capability::ReadGit,
        ),
        (
            "mmmux_git",
            json!({ "action": "commit" }),
            Capability::WriteFs,
        ),
        (
            "mmmux_call",
            json!({ "method": "mmmux.agent.task.dispatch" }),
            Capability::DispatchAgent,
        ),
    ] {
        assert_eq!(
            required_capability_for_tool(mm_tool, &args),
            Some(expected_cap),
            "canonical tool {mm_tool} must map to {expected_cap:?}"
        );
    }
    let legacy_dev = format!("{}_{}", "herdr", "devices");
    let legacy_read = format!("{}_{}", "herdr", "fs_read");
    let legacy_rpc = format!("{}_{}.core.status", "herdr", "mcp");
    assert_eq!(required_capability_for_tool(&legacy_dev, &json!({})), None);
    assert_eq!(required_capability_for_tool(&legacy_read, &json!({})), None);
    assert_eq!(
        required_capability_for_tool("mmmux_call", &json!({ "method": legacy_rpc })),
        None
    );

    use mmmux_proto::orchestration::{ArtifactVerificationReceipt, LoopTerminalOutcome};
    let receipt = ArtifactVerificationReceipt {
        artifact_head_sha: "abc1234".to_owned(),
        verifier_id: "v20-refactor-verify".to_owned(),
        outcome: LoopTerminalOutcome::Accepted,
        attempt: 1,
        max_attempts: 3,
    };
    assert!(receipt.validate().is_ok());
    assert!(receipt.is_accepted());

    let exhausted = ArtifactVerificationReceipt {
        outcome: LoopTerminalOutcome::Exhausted,
        attempt: 3,
        ..receipt
    };
    assert!(exhausted.validate().is_ok());
    assert!(!exhausted.is_accepted());

    use mmmux_proto::orchestration::{
        DecisionGateKind, WakeChannelKind, WakeDeliveryMode, WakeDeliveryReceipt,
        WakeDeliveryStatus, WakeEvent, WakeTargetConfig,
    };
    let wake = WakeEvent {
        event_id: "wk_01".to_owned(),
        run_id: "run_1".to_owned(),
        task_id: "task_1".to_owned(),
        dispatch_id: "disp_1".to_owned(),
        pane_id: "pane_hc_01".to_owned(),
        device_id: "dev_1".to_owned(),
        outcome: LoopTerminalOutcome::Blocked,
        artifact_head_sha: Some("24eda63".to_owned()),
        compact_summary: "Awaiting Tier 3 approval".to_owned(),
        decision_gate: Some(DecisionGateKind::CommandApproval),
        created_at_ms: 1_700_000_000_000,
    };
    assert!(wake.validate().is_ok());
    let line = wake.format_compact_receipt();
    assert!(line.starts_with("[mmmux wake] event=wk_01"));
    assert!(line.contains("outcome=blocked"));
    assert!(line.contains("sha=24eda63"));

    let bad_ansi = WakeEvent {
        compact_summary: "\x1b[31mred\x1b[0m".to_owned(),
        ..wake.clone()
    };
    assert!(bad_ansi.validate().is_err());

    let bad_target = WakeTargetConfig {
        target_id: "tg_1".to_owned(),
        label: "Bot".to_owned(),
        channel: WakeChannelKind::Webhook,
        mode: WakeDeliveryMode::NotifyOnly,
        endpoint_url: Some("http://insecure.example/hook".to_owned()),
        enabled: true,
    };
    assert!(bad_target.validate().is_err());

    let receipt = WakeDeliveryReceipt {
        event_id: "wk_01".to_owned(),
        action_id: "act_01".to_owned(),
        target_id: "tg_1".to_owned(),
        channel: WakeChannelKind::ExtensionDom,
        status: WakeDeliveryStatus::Delivered,
        detail: Some("semi_auto_draft".to_owned()),
        delivered_at_ms: 1_700_000_001_000,
    };
    assert!(receipt.validate().is_ok());

    use mmmux_proto::orchestration::{
        MAX_EXTERNAL_AI_SUMMARY_BYTES, StatusConfidence, TaskChannelKind, TaskEventPayloadMode,
        TaskExecutionStatus, TaskStatusEvent, TaskWaitOutcome, TaskWaitResponse,
    };
    let ev = TaskStatusEvent {
        event_id: "01944200-0000-7000-8000-000000000001".to_owned(),
        device_id: "dev_studio".to_owned(),
        local_seq: 1,
        cloud_cursor: Some(12),
        task_id: "task_1".to_owned(),
        parent_session: Some("run_1".to_owned()),
        turn_id: Some("turn_1".to_owned()),
        dispatch_id: Some("disp_1".to_owned()),
        channel: TaskChannelKind::Hc,
        target: "w4Y:p2".to_owned(),
        prev_status: TaskExecutionStatus::Working,
        status: TaskExecutionStatus::Done,
        status_confidence: StatusConfidence::Exact,
        payload_mode: TaskEventPayloadMode::CompactSummaryRedacted,
        summary: Some("cargo test passed (0 failed)".to_owned()),
        summary_sha256: Some("abc123".to_owned()),
        encrypted_payload_b64: None,
        completed_at_ms: 1_700_000_002_000,
    };
    assert!(ev.validate().is_ok());
    let wake_from_ev = ev.to_wake_event("run_1");
    assert_eq!(wake_from_ev.event_id, ev.event_id);
    assert_eq!(wake_from_ev.outcome, LoopTerminalOutcome::Accepted);

    let too_long = TaskStatusEvent {
        summary: Some("x".repeat(MAX_EXTERNAL_AI_SUMMARY_BYTES + 1)),
        ..ev.clone()
    };
    assert!(too_long.validate().is_err());

    let exec_ev = TaskStatusEvent {
        channel: TaskChannelKind::Exec,
        target: "bg_1_1".to_owned(),
        task_id: "bg_1_1".to_owned(),
        ..ev.clone()
    };
    assert_eq!(TaskChannelKind::Exec.as_str(), "exec");
    assert_eq!(
        serde_json::to_string(&TaskChannelKind::Exec).unwrap(),
        "\"exec\""
    );
    let decoded_kind: TaskChannelKind = serde_json::from_str("\"exec\"").unwrap();
    assert_eq!(decoded_kind, TaskChannelKind::Exec);
    assert!(exec_ev.validate().is_ok());

    let native_ev = TaskStatusEvent {
        channel: TaskChannelKind::MmNative,
        target: "mm_native:pty_1".to_owned(),
        task_id: "mm_native:pty_1".to_owned(),
        ..ev.clone()
    };
    assert_eq!(TaskChannelKind::MmNative.as_str(), "mm_native");
    assert_eq!(
        serde_json::to_string(&TaskChannelKind::MmNative).unwrap(),
        "\"mm_native\""
    );
    assert_eq!(
        serde_json::from_str::<TaskChannelKind>("\"mm_native\"").unwrap(),
        TaskChannelKind::MmNative
    );
    assert!(native_ev.validate().is_ok());

    let wait_resp = TaskWaitResponse {
        outcome: TaskWaitOutcome::StillRunning,
        cloud_cursor: 12,
        timed_out: true,
        events: vec![],
    };
    let wait_json = serde_json::to_string(&wait_resp).expect("serialize wait resp");
    assert!(wait_json.contains("still_running"));

    // Read-only MCP task_events & task_wait are allowed on FreeStarter.
    assert_eq!(
        required_capability_for_tool("task_events", &json!({})),
        Some(Capability::InspectDevices)
    );
    assert_eq!(
        required_capability_for_tool("task_wait", &json!({})),
        Some(Capability::InspectDevices)
    );
}
