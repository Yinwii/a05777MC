//! Live-TCP End-to-End Speed / Fly / Phase Zero-False-Positive & Cheat Detection Regression Suite.
//!
//! Runs against REAL live-TCP `a05777MC` servers with `AnticheatConfig::default()` ENABLED across
//! Minecraft `1.8.9 (47)`, `1.21.4 (769)`, and `26.4.1 (779)` to verify:
//! 1. Duels Survival cancelled `BlockBreakEvent` + 1-RTT walk-in (`Phase` = 0 FP) AND cancelled
//!    wooden door toggle + 1-RTT step-in (`Phase` = 0 FP).
//! 2. `1.21.4` & `26.4.1` connected cobblestone walls (`139`), cross-chunk seam fences (`85`) &
//!    corner stairs across `x=15/x=16`, brushing parallel along connected walls/fences (0 FP),
//!    adjacent-edit modern neighbor refresh, AND real-TCP raw wire verification that setback
//!    3x3x3 `BlockChange` resync preserves 100% neighbor-connected state IDs!
//! 3. NoDebuff Speed II 1-RTT transition + 180° self-pot flick + Speed II expiry (1-RTT dual
//!    state) + Food `20 -> 19` 1-RTT eat-threshold grace + Steak consumption finish (`EntityStatus(9)`)
//!    (`Speed` / `Fly` = 0 FP).
//! 4. Rapid 2-hit combo knockback (fishing rod -> immediate sword KB 2 ticks later) + cancelled
//!    melee attack (`PlayerDamageEvent` cancelled) + `26.4.1` `StartSprinting` / `StopSneaking`
//!    ordering (`Fly` / `Speed` / `Velocity` = 0 FP).
//! 5. True positives still caught cleanly across `1.8.9`, `1.21.4`, and `26.4.1`:
//!    - Genuine `+30%` flat Speed hack -> `Speed` violation.
//!    - Genuine mid-air Fly hover -> `Fly` violation.
//!    - Genuine `DeepPhase` walking straight through an unbroken solid stone wall -> `Phase` violation.

use anyhow::{bail, Context};
use a05777mc_anticheat::CheckType;
use a05777mc_integration_tests::multiversion_codec::{
    decode_login_clientbound, encode_login_start, DecodedLoginPacket,
};
use a05777mc_integration_tests::MockMcClient;
use a05777mc_plugin::{
    AnticheatViolationEvent, BlockBreakEvent, EventPriority, PlayerDamageEvent, ServerHandle,
};
use a05777mc_protocol::multiversion::{
    read_versioned_position, translate_block_state, translate_block_state_with_neighbors,
    ConfigClientbound, ConfigServerbound, ProtocolVersion,
};
use a05777mc_protocol::{
    EntityActionKind, HandshakingServerbound, MinecraftStream, NextState, PacketReader,
    PlayClientbound, UseEntityAction,
};
use a05777mc_server::{RunningServer, ServerBuilder};
use a05777mc_types::{
    offline_uuid, AnticheatConfig, BlockPos, BlockState, EntityId, ItemStack, Location,
    ServerConfig, ServerLanguage,
};
use a05777mc_world::block;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::TcpStream;
use tokio::time::timeout;
use uuid::Uuid;

const VERSIONS: [ProtocolVersion; 3] = [
    ProtocolVersion::V1_8_9,
    ProtocolVersion::V1_21_4,
    ProtocolVersion::V26_4_1,
];

const MODERN_VERSIONS: [ProtocolVersion; 2] = [ProtocolVersion::V1_21_4, ProtocolVersion::V26_4_1];

#[derive(Clone, Debug)]
#[allow(dead_code)]
struct ViolationRecord {
    uuid: Uuid,
    check_name: String,
    vl: f64,
    detail: String,
}

type ViolationLog = Arc<Mutex<Vec<ViolationRecord>>>;

fn start_default_ac_server(pvp: bool) -> anyhow::Result<(RunningServer, ViolationLog)> {
    let mut cfg = ServerConfig {
        anticheat: AnticheatConfig::default(),
        ..Default::default()
    };
    cfg.network.bind_address = "127.0.0.1:0".to_string();
    cfg.network.online_mode = false;
    cfg.world.level_type = "flat".to_string();
    cfg.world.view_distance = 5;
    cfg.world.pvp = pvp;
    cfg.plugins.enabled = false;

    let server = ServerBuilder::new(cfg)
        .without_disk_persistence()
        .without_dynamic_plugins()
        .build()?
        .start()?;
    server
        .world()
        .set_spawn_location(Location::new(0.5, 4.0, 0.5, 0.0, 0.0, true));

    let v_log: ViolationLog = Arc::new(Mutex::new(Vec::new()));
    {
        let log = Arc::clone(&v_log);
        server
            .plugin_events()
            .register::<AnticheatViolationEvent, _>(
                "ac-zero-fp-e2e",
                EventPriority::Monitor,
                move |ev| {
                    log.lock().unwrap().push(ViolationRecord {
                        uuid: ev.uuid,
                        check_name: ev.check_name.clone(),
                        vl: ev.vl,
                        detail: ev.detail.clone(),
                    });
                },
            );
    }

    Ok((server, v_log))
}

async fn login_active(
    addr: SocketAddr,
    ver: ProtocolVersion,
    name: &str,
    handle: &Arc<dyn ServerHandle>,
) -> anyhow::Result<(MockMcClient, Uuid, EntityId)> {
    let mut client = MockMcClient::connect_and_login_version(addr, ver, name).await?;
    let (_, _) = client
        .recv_until(Duration::from_secs(5), true, |pkt| {
            matches!(pkt, PlayClientbound::PlayerListHeaderAndFooter { .. }).then_some(())
        })
        .await
        .with_context(|| format!("login_active({name}, {ver})"))?;

    let uuid = client.uuid().expect("logged-in UUID");
    let mut eid = None;
    for _ in 0..40 {
        if let Some(snap) = handle.get_player(uuid) {
            eid = Some(snap.entity_id);
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let eid = eid.with_context(|| format!("player snapshot missing for {name}"))?;
    client
        .send_position_and_look(0.5, 4.0, 0.5, 0.0, 0.0, true)
        .await?;
    let _ = client.collect_for(Duration::from_millis(220), true).await?;
    Ok((client, uuid, eid))
}

async fn teleport_ground_active(
    client: &mut MockMcClient,
    handle: &Arc<dyn ServerHandle>,
    uuid: Uuid,
    loc: Location,
) -> anyhow::Result<()> {
    handle.teleport_player(uuid, loc)?;
    let (_, _) = client
        .recv_until(Duration::from_secs(3), true, |pkt| match pkt {
            PlayClientbound::PlayerPositionAndLook { x, y, z, .. }
                if (*x - loc.x).abs() < 0.25
                    && (*y - loc.y).abs() < 0.25
                    && (*z - loc.z).abs() < 0.25 =>
            {
                Some(())
            }
            _ => None,
        })
        .await
        .with_context(|| format!("teleport_ground_active to {loc:?}"))?;

    client
        .send_position_and_look(loc.x, loc.y, loc.z, loc.yaw, loc.pitch, loc.on_ground)
        .await?;
    let _ = client.collect_for(Duration::from_millis(110), true).await?;
    client
        .send_position_and_look(loc.x, loc.y, loc.z, loc.yaw, loc.pitch, loc.on_ground)
        .await?;
    let _ = client.collect_for(Duration::from_millis(55), true).await?;
    Ok(())
}

fn violations_for(log: &ViolationLog, uuid: Uuid) -> Vec<ViolationRecord> {
    log.lock()
        .unwrap()
        .iter()
        .filter(|v| v.uuid == uuid)
        .cloned()
        .collect()
}

fn clear_violations_for(log: &ViolationLog, uuid: Uuid) {
    log.lock().unwrap().retain(|v| v.uuid != uuid);
}

fn assert_zero_violations(log: &ViolationLog, uuid: Uuid, ver: ProtocolVersion, label: &str) {
    let vs = violations_for(log, uuid);
    assert!(
        vs.is_empty(),
        "[{ver}] Expected ZERO violations during `{label}`, got: {vs:?}"
    );
}

fn has_check_violation(log: &ViolationLog, uuid: Uuid, check: CheckType) -> bool {
    let name_en = check.localized_name(ServerLanguage::En);
    let name_zh = check.localized_name(ServerLanguage::Zh);
    log.lock().unwrap().iter().any(|v| {
        v.uuid == uuid
            && (v.check_name == name_en
                || v.check_name == name_zh
                || v.check_name.contains(name_en))
    })
}

#[inline]
fn quantize_vel(v: f64) -> f64 {
    f64::from((v * 8000.0).round() as i16) / 8000.0
}

/// Minimal raw-TCP client for `1.21.4 (769)` and `26.4.1 (779)` that inspects raw modern
/// `BlockChange` wire VarInt block state IDs without reverse-mapping them to 1.8.9 IDs.
struct RawModernBlockWireClient {
    stream: MinecraftStream<TcpStream>,
    version: ProtocolVersion,
    uuid: Uuid,
}

impl RawModernBlockWireClient {
    async fn connect_and_login(
        addr: SocketAddr,
        version: ProtocolVersion,
        name: &str,
    ) -> anyhow::Result<Self> {
        let tcp = TcpStream::connect(addr).await?;
        let _ = tcp.set_nodelay(true);
        let mut stream = MinecraftStream::new(tcp);

        stream
            .write_packet(&HandshakingServerbound::Handshake {
                protocol_version: version.protocol,
                server_address: "127.0.0.1".to_string(),
                server_port: addr.port(),
                next_state: NextState::Login,
            })
            .await?;

        let start_payload = encode_login_start(version, name, offline_uuid(name));
        stream.write_raw_packet(0x00, &start_payload).await?;

        let mut pending_compression: Option<i32> = None;
        let uuid = loop {
            let (pkt_id, payload) =
                timeout(Duration::from_secs(5), stream.read_raw_packet()).await??;
            match decode_login_clientbound(version, pkt_id, &payload)? {
                DecodedLoginPacket::SetCompression { threshold } => {
                    if version.uses_26_4_deferred_connection_options() {
                        pending_compression = Some(threshold);
                    } else {
                        stream.set_compression(threshold);
                    }
                }
                DecodedLoginPacket::Disconnect(reason) => {
                    bail!("raw modern client disconnected during login: {reason:?}");
                }
                DecodedLoginPacket::LoginSuccess { uuid, .. } => break uuid,
                other => bail!("unexpected login packet: {other:?}"),
            }
        };

        // Configuration phase (1.20.2+ / 26.4.1)
        stream.write_raw_packet(0x03, &[]).await?; // LoginAcknowledged
        if let Some(threshold) = pending_compression {
            stream.set_compression(threshold);
        }
        let (info_id, info_payload) = ConfigServerbound::ClientInformation {
            locale: "en_US".to_string(),
            view_distance: 5,
            chat_mode: 0,
            chat_colors: true,
            displayed_skin_parts: 0x7F,
            main_hand: 1,
            enable_text_filtering: false,
            allow_server_listings: true,
            particle_status: Some(0),
        }
        .encode(version);
        stream.write_raw_packet(info_id, &info_payload).await?;

        loop {
            let (pkt_id, payload) =
                timeout(Duration::from_secs(5), stream.read_raw_packet()).await??;
            match ConfigClientbound::decode(pkt_id, &payload, version)? {
                ConfigClientbound::KeepAlive { id } => {
                    let (rid, rpl) = ConfigServerbound::KeepAlive { id }.encode(version);
                    stream.write_raw_packet(rid, &rpl).await?;
                }
                ConfigClientbound::Ping { id } => {
                    let (rid, rpl) = ConfigServerbound::Pong { id }.encode(version);
                    stream.write_raw_packet(rid, &rpl).await?;
                }
                ConfigClientbound::ClientboundKnownPacks { packs } => {
                    let (rid, rpl) =
                        ConfigServerbound::ServerboundKnownPacks { packs }.encode(version);
                    stream.write_raw_packet(rid, &rpl).await?;
                }
                ConfigClientbound::FinishConfiguration => {
                    let (rid, rpl) =
                        ConfigServerbound::AcknowledgeFinishConfiguration.encode(version);
                    stream.write_raw_packet(rid, &rpl).await?;
                    break;
                }
                ConfigClientbound::Disconnect { reason } => {
                    bail!("raw modern client disconnected during config: {reason:?}");
                }
                _ => {}
            }
        }

        let mut client = Self {
            stream,
            version,
            uuid,
        };
        // Drain initial join burst until PlayerListHeaderAndFooter while answering KeepAlive/Ping/TP/ChunkBatch.
        client.drain_raw_block_changes(Duration::from_millis(600)).await?;
        Ok(client)
    }

    async fn drain_raw_block_changes(
        &mut self,
        dur: Duration,
    ) -> anyhow::Result<HashMap<BlockPos, i32>> {
        let ids = self.version.clientbound_ids_ref();
        let sb_ids = self.version.serverbound_ids_ref();
        let deadline = Instant::now() + dur;
        let mut raw_changes = HashMap::new();

        while let Some(rem) = deadline.checked_duration_since(Instant::now()) {
            if rem.is_zero() {
                break;
            }
            let Ok(res) = timeout(rem, self.stream.read_raw_packet()).await else {
                break;
            };
            let (pkt_id, payload) = res?;
            let mut r = PacketReader::new(&payload);
            if pkt_id == ids.block_change {
                let loc = read_versioned_position(&mut r, self.version)?;
                let raw_state = r.read_varint()?;
                raw_changes.insert(loc, raw_state);
            } else if pkt_id == ids.keep_alive {
                let ka = r.read_i64()?;
                let mut w = a05777mc_protocol::PacketWriter::new();
                w.write_i64(ka);
                self.stream
                    .write_raw_packet(sb_ids.keep_alive, &w.into_inner())
                    .await?;
            } else if pkt_id == ids.ping {
                let ping_id = r.read_i32()?;
                let mut w = a05777mc_protocol::PacketWriter::new();
                w.write_i32(ping_id);
                self.stream
                    .write_raw_packet(sb_ids.pong, &w.into_inner())
                    .await?;
            } else if pkt_id == ids.chunk_batch_finished {
                let mut w = a05777mc_protocol::PacketWriter::new();
                w.write_f32(25.0);
                self.stream
                    .write_raw_packet(sb_ids.chunk_batch_received, &w.into_inner())
                    .await?;
            } else if pkt_id == ids.player_position_and_look {
                // `>= 768` (1.21.2+): teleport_id, x, y, z, vx, vy, vz, yaw, pitch, flags
                let tid = r.read_varint()?;
                let x = r.read_f64()?;
                let y = r.read_f64()?;
                let z = r.read_f64()?;
                let _vx = r.read_f64()?;
                let _vy = r.read_f64()?;
                let _vz = r.read_f64()?;
                let yaw = r.read_f32()?;
                let pitch = r.read_f32()?;
                let mut w = a05777mc_protocol::PacketWriter::new();
                w.write_varint(tid);
                if self.version.protocol >= 777 {
                    w.write_f64(x);
                    w.write_f64(y);
                    w.write_f64(z);
                    w.write_f32(yaw);
                    w.write_f32(pitch);
                }
                self.stream
                    .write_raw_packet(sb_ids.confirm_teleportation, &w.into_inner())
                    .await?;
            }
        }
        Ok(raw_changes)
    }

    async fn send_position_and_look(
        &mut self,
        x: f64,
        y: f64,
        z: f64,
        yaw: f32,
        pitch: f32,
        on_ground: bool,
    ) -> anyhow::Result<()> {
        let (pkt_id, payload) = a05777mc_integration_tests::multiversion_codec::encode_play_serverbound(
            self.version,
            &a05777mc_protocol::PlayServerbound::PlayerPositionAndLook {
                x,
                feet_y: y,
                z,
                yaw,
                pitch,
                on_ground,
            },
            0,
        )?;
        self.stream.write_raw_packet(pkt_id, &payload).await?;
        Ok(())
    }
}

/// Scenario 1 & 2:
/// - Duels Survival cancelled `BlockBreakEvent` + 1-RTT walk-in (`Phase` = 0 FP across 1.8.9 / 1.21.4 / 26.4.1).
/// - Cancelled wooden door toggle (`revert_client_toggleable_block`) + 1-RTT step-in (`Phase` = 0 FP).
/// - `1.21.4` & `26.4.1` connected cobblestone wall (`139`), cross-chunk seam fence (`85`) & corner
///   stair across `x=15/x=16`: brushing parallel along walls/fences = 0 FP, AND real-TCP raw wire
///   verification that adjacent edits and 3x3x3 setback resyncs preserve 100% neighbor-connected IDs!
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancelled_break_connected_walls_cross_chunk_seam_and_setback_resync_e2e() -> anyhow::Result<()> {
    let (server, v_log) = start_default_ac_server(true)?;
    let addr = server.local_addr();
    let handle = server.server_handle();
    let world = server.world();

    // Cancel ALL BlockBreakEvents (mimics Duels Survival / BedWars unbreakable arena map blocks).
    server.plugin_events().register::<BlockBreakEvent, _>(
        "duels-protect-blocks",
        EventPriority::Normal,
        |ev| {
            ev.cancelled = true;
        },
    );

    // 1. Duels arena wall at (6, 4..=5, 4) and wooden door at (6, 4..=5, 8)
    handle.set_block(BlockPos::new(6, 4, 4), BlockState::new(block::STONE, 0))?;
    handle.set_block(BlockPos::new(6, 5, 4), BlockState::new(block::STONE, 0))?;
    handle.set_block(BlockPos::new(6, 4, 8), BlockState::new(block::WOODEN_DOOR, 0))?;
    handle.set_block(BlockPos::new(6, 5, 8), BlockState::new(block::WOODEN_DOOR, 8))?;

    // 2. Connected cobblestone wall along x=10..=14, y=4, z=10
    for x in 10..=14 {
        handle.set_block(BlockPos::new(x, 4, 10), BlockState::new(139, 0))?;
    }
    // 3. Cross-chunk seam fence across x=15 (chunk 0) and x=16 (chunk 1) at y=4, z=12
    handle.set_block(BlockPos::new(15, 4, 12), BlockState::new(block::FENCE, 0))?;
    handle.set_block(BlockPos::new(16, 4, 12), BlockState::new(block::FENCE, 0))?;
    // 4. Cross-chunk corner oak stairs across x=15 and x=16 at y=4, z=14
    handle.set_block(BlockPos::new(15, 4, 14), BlockState::new(block::OAK_STAIRS, 2))?; // facing south
    handle.set_block(BlockPos::new(16, 4, 14), BlockState::new(block::OAK_STAIRS, 0))?; // facing east

    for (idx, ver) in VERSIONS.into_iter().enumerate() {
        let name = format!("PhaseZeroFp{idx}");
        let (mut client, uuid, _eid) = login_active(addr, ver, &name, &handle).await?;
        clear_violations_for(&v_log, uuid);

        // --- 1A. Duels Survival Cancelled Block Break + 1-RTT Walk-In ---
        // Equip Efficiency V Diamond Pickaxe so breaking stone takes ~2 ticks (legit vanilla time).
        let eff5_pick = ItemStack::new(278, 1, 0).with_enchants(&[(32, 5)]);
        handle.set_player_slot(uuid, 36, Some(eff5_pick));
        teleport_ground_active(
            &mut client,
            &handle,
            uuid,
            Location::new(5.68, 4.0, 4.5, -90.0, 0.0, true),
        )
        .await?;
        clear_violations_for(&v_log, uuid);
        // Player mines BOTH (6,4,4) and (6,5,4); server cancels both and restores via BlockChange + on_cancelled_block_break.
        client.send_digging(0, BlockPos::new(6, 4, 4), 4).await?;
        tokio::time::sleep(Duration::from_millis(160)).await;
        client.send_digging(2, BlockPos::new(6, 4, 4), 4).await?;
        client.send_digging(0, BlockPos::new(6, 5, 4), 4).await?;
        tokio::time::sleep(Duration::from_millis(160)).await;
        client.send_digging(2, BlockPos::new(6, 5, 4), 4).await?;
        // Walk into the edge of (6,4..=5,4) at authentic vanilla walk accel during the 1-RTT window
        // (AABB max_x = 5.778 + 0.3 = 6.078 -> 5.880 + 0.3 = 6.180 inside the cancelled-break blocks!),
        // then step back cleanly after receiving the restoring BlockChanges.
        client.send_position(5.778, 4.0, 4.5, true).await?;
        tokio::time::sleep(Duration::from_millis(52)).await;
        client.send_position(5.880, 4.0, 4.5, true).await?;
        tokio::time::sleep(Duration::from_millis(52)).await;
        client.send_position(5.780, 4.0, 4.5, true).await?;
        tokio::time::sleep(Duration::from_millis(52)).await;
        client.send_position(5.680, 4.0, 4.5, true).await?;
        let _ = client.collect_for(Duration::from_millis(80), true).await?;
        assert_zero_violations(&v_log, uuid, ver, "Duels cancelled block break + 1-RTT walk-in");

        // --- 1B. Cancelled Wooden Door Toggle + 1-RTT Step-In ---
        teleport_ground_active(
            &mut client,
            &handle,
            uuid,
            Location::new(5.68, 4.0, 8.5, -90.0, 0.0, true),
        )
        .await?;
        // Right-click wooden door (6,4,8) -> server reverts both halves + on_cancelled_block_toggle
        client
            .send_block_placement(BlockPos::new(6, 4, 8), 4, None, 0, 8, 8)
            .await?;
        client.send_position(5.778, 4.0, 8.5, true).await?;
        tokio::time::sleep(Duration::from_millis(52)).await;
        client.send_position(5.680, 4.0, 8.5, true).await?;
        let _ = client.collect_for(Duration::from_millis(80), true).await?;
        assert_zero_violations(&v_log, uuid, ver, "cancelled wooden door toggle + 1-RTT step-in");

        // --- 2A. Brush tightly parallel along straight cobblestone wall (139) and cross-chunk fence (85) ---
        // Connected cobblestone wall spans z=[10.25, 10.75] (width 0.5, thickness 0.25 on each side of center);
        // player brushing along z = 9.95 (AABB max_z = 10.25, flush against connected wall side!).
        teleport_ground_active(
            &mut client,
            &handle,
            uuid,
            Location::new(10.5, 4.0, 9.94, -90.0, 0.0, true),
        )
        .await?;
        let mut wx = 10.5_f64;
        let mut wvx = 0.0_f64;
        for _ in 0..16 {
            wvx += 0.098;
            wx += wvx;
            wvx *= 0.546;
            client.send_position(wx, 4.0, 9.94, true).await?;
            tokio::time::sleep(Duration::from_millis(52)).await;
        }
        assert_zero_violations(&v_log, uuid, ver, "brushing parallel along connected cobblestone wall");

        // Cross-chunk seam oak fence (85) at (15,4,12) and (16,4,12): fence spans z=[12.375, 12.625];
        // player walks parallel right at z = 12.06 (AABB max_z = 12.36, flush alongside cross-chunk fence!).
        teleport_ground_active(
            &mut client,
            &handle,
            uuid,
            Location::new(14.6, 4.0, 12.06, -90.0, 0.0, true),
        )
        .await?;
        let mut fx = 14.6_f64;
        let mut fvx = 0.0_f64;
        for _ in 0..12 {
            fvx += 0.098;
            fx += fvx;
            fvx *= 0.546;
            client.send_position(fx, 4.0, 12.06, true).await?;
            tokio::time::sleep(Duration::from_millis(52)).await;
        }
        assert_zero_violations(&v_log, uuid, ver, "walking parallel across x=15/x=16 cross-chunk fence seam");

        client.disconnect().await?;
    }

    // --- 2B. Real-TCP Raw Wire Check on 1.21.4 (769) & 26.4.1 (779): ---
    // Verify BOTH:
    //   (a) Adjacent block edit sends neighbor-resolved `BlockChange` for cobblestone wall & cross-chunk fence.
    //   (b) Triggering a Phase/Fly setback next to a connected cobblestone wall + 2-block door sends
    //       3x3x3 `BlockChange` resync packets whose raw modern state IDs match
    //       `translate_block_state_with_neighbors` 1:1 (NOT stripped isolated `translate_block_state`)!
    let door_lower = BlockPos::new(12, 4, 10);
    let _ = door_lower; // wall is at (12,4,10), place a 2-block door right next to a second wall at (12, 4, 16)
    let resync_wall_mid = BlockPos::new(12, 4, 16);
    handle.set_block(BlockPos::new(11, 4, 16), BlockState::new(139, 0))?;
    handle.set_block(resync_wall_mid, BlockState::new(139, 0))?;
    handle.set_block(BlockPos::new(13, 4, 16), BlockState::new(139, 0))?;
    let resync_door_lo = BlockPos::new(12, 4, 17);
    let resync_door_hi = BlockPos::new(12, 5, 17);
    handle.set_block(resync_door_lo, BlockState::new(block::WOODEN_DOOR, 1))?;
    handle.set_block(resync_door_hi, BlockState::new(block::WOODEN_DOOR, 8))?;

    for (idx, ver) in MODERN_VERSIONS.into_iter().enumerate() {
        let mut raw = RawModernBlockWireClient::connect_and_login(
            addr,
            ver,
            &format!("RawWire{idx}"),
        )
        .await?;

        // (a) Place a stone block at (15, 4, 11) adjacent to cross-chunk fence (15, 4, 12) ->
        //     server MUST push a refreshed BlockChange for (15, 4, 12) with connected north+east state!
        let fence_seam = BlockPos::new(15, 4, 12);
        let adj_stone = BlockPos::new(15, 4, 11);
        handle.set_block(adj_stone, BlockState::new(block::STONE, 0))?;
        let changes = raw.drain_raw_block_changes(Duration::from_millis(250)).await?;
        let expected_fence_id = translate_block_state_with_neighbors(
            BlockState::new(block::FENCE, 0),
            fence_seam,
            ver,
            |p| world.get_block_if_loaded(p),
        );
        let isolated_fence_id = translate_block_state(BlockState::new(block::FENCE, 0), ver);
        assert_ne!(
            expected_fence_id, isolated_fence_id,
            "[{ver}] connected cross-chunk fence state must differ from isolated fence"
        );
        assert_eq!(
            changes.get(&fence_seam).copied(),
            Some(expected_fence_id),
            "[{ver}] adjacent edit must emit neighbor-resolved BlockChange for seam fence (15,4,12)"
        );
        handle.set_block(adj_stone, BlockState::AIR)?;
        let _ = raw.drain_raw_block_changes(Duration::from_millis(120)).await?;

        // (b) Teleport flush next to connected cobblestone wall (12, 4, 16) & 2-block door
        //     (12, 4..=5, 17) at y=4.0, then trigger a controlled Phase setback directly into
        //     (12, 4, 16) so `anticheat_bridge` emits its 3x3x3 resync centered at (12, 4, 16)
        //     covering `(11..=13, 3..=5, 15..=17)` — BOTH the cobblestone wall AND BOTH halves
        //     of the 2-block oak door!
        handle.teleport_player(raw.uuid, Location::new(12.5, 4.0, 15.65, 0.0, 0.0, true))?;
        let _ = raw.drain_raw_block_changes(Duration::from_millis(150)).await?;
        raw.send_position_and_look(12.5, 4.0, 15.65, 0.0, 0.0, true).await?;
        tokio::time::sleep(Duration::from_millis(60)).await;
        raw.send_position_and_look(12.5, 4.0, 15.65, 0.0, 0.0, true).await?;
        tokio::time::sleep(Duration::from_millis(60)).await;

        // Deliberate Phase straight into the wall at (12, 4, 16) to force a Phase setback at y=4.0!
        for &pz in &[16.05, 16.35, 16.65] {
            raw.send_position_and_look(12.5, 4.0, pz, 0.0, 0.0, true).await?;
            tokio::time::sleep(Duration::from_millis(55)).await;
        }
        let setback_changes = raw.drain_raw_block_changes(Duration::from_millis(350)).await?;
        let expected_wall_id = translate_block_state_with_neighbors(
            BlockState::new(139, 0),
            resync_wall_mid,
            ver,
            |p| world.get_block_if_loaded(p),
        );
        let isolated_wall_id = translate_block_state(BlockState::new(139, 0), ver);
        assert_ne!(
            expected_wall_id, isolated_wall_id,
            "[{ver}] connected wall state must differ from isolated wall"
        );
        assert_eq!(
            setback_changes.get(&resync_wall_mid).copied(),
            Some(expected_wall_id),
            "[{ver}] setback 3x3x3 BlockChange resync MUST preserve connected cobblestone wall state (got {setback_changes:?})"
        );

        let expected_door_lo = translate_block_state_with_neighbors(
            BlockState::new(block::WOODEN_DOOR, 1),
            resync_door_lo,
            ver,
            |p| world.get_block_if_loaded(p),
        );
        let expected_door_hi = translate_block_state_with_neighbors(
            BlockState::new(block::WOODEN_DOOR, 8),
            resync_door_hi,
            ver,
            |p| world.get_block_if_loaded(p),
        );
        let isolated_door_hi = translate_block_state(BlockState::new(block::WOODEN_DOOR, 8), ver);
        assert_ne!(
            expected_door_hi, isolated_door_hi,
            "[{ver}] upper door half facing=south (from lower meta=1) must differ from isolated upper door"
        );
        assert_eq!(
            setback_changes.get(&resync_door_lo).copied(),
            Some(expected_door_lo),
            "[{ver}] setback 3x3x3 BlockChange resync MUST preserve lower door half state"
        );
        assert_eq!(
            setback_changes.get(&resync_door_hi).copied(),
            Some(expected_door_hi),
            "[{ver}] setback 3x3x3 BlockChange resync MUST preserve upper door half facing from lower half"
        );
    }

    server.shutdown();
    server.wait_stopped().await;
    Ok(())
}

/// Scenario 3 & 4:
/// - NoDebuff Speed II 1-RTT transition + 180° self-pot flick + Speed II expiry + Food `20 -> 19`
///   1-RTT eat-threshold grace + Steak consumption finish (`EntityStatus(9)`) -> 0 FP!
/// - Rapid 2-hit combo KB (Rod -> immediate Sword 2 ticks later) + cancelled melee attack
///   (`PlayerDamageEvent` cancelled) + `26.4.1` `StartSprinting`/`StopSneaking` ordering -> 0 FP!
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nodebuff_speed2_flick_steak_and_rapid_combo_kb_zero_fp_e2e() -> anyhow::Result<()> {
    let (server, v_log) = start_default_ac_server(true)?;
    let addr = server.local_addr();
    let handle = server.server_handle();

    // Register a cancellable PlayerDamageEvent listener so we can test `clear_must_attack_slow`
    // on cancelled PvP melee attacks (Duels countdown / teammate friendly fire / Lobby).
    server.plugin_events().register::<PlayerDamageEvent, _>(
        "cancel-all-pvp-for-test",
        EventPriority::Normal,
        |ev| {
            ev.cancelled = true;
        },
    );

    // Spawn a stationary dummy victim on 1.8.9 for cancelled melee attack testing.
    let (mut dummy, dummy_uuid, dummy_eid) =
        login_active(addr, ProtocolVersion::V1_8_9, "DummyTarget", &handle).await?;
    teleport_ground_active(
        &mut dummy,
        &handle,
        dummy_uuid,
        Location::new(-10.5, 4.0, 2.0, 0.0, 0.0, true),
    )
    .await?;

    for (idx, ver) in VERSIONS.into_iter().enumerate() {
        let name = format!("NoDebuff{idx}");
        let (mut client, uuid, eid) = login_active(addr, ver, &name, &handle).await?;
        let lane_x = 30.5 + (idx as f64) * 12.0;

        // --- 3A. Speed II 1-RTT Transition + Speed II Sprint + 180° Self-Pot Flick + Speed II Expiry ---
        teleport_ground_active(
            &mut client,
            &handle,
            uuid,
            Location::new(lane_x, 4.0, 0.5, 0.0, 0.0, true),
        )
        .await?;
        clear_violations_for(&v_log, uuid);

        // Give Splash Healing II in slot 0 (hotbar index 36)
        let splash_heal = ItemStack::new(373, 4, 16421);
        handle.set_player_slot(uuid, 36, Some(splash_heal.clone()));
        let _ = client.collect_for(Duration::from_millis(60), true).await?;

        // Start sprinting at Speed 0
        client
            .send_entity_action(eid, EntityActionKind::StartSprinting, 0)
            .await?;
        let mut z = 0.5_f64;
        let mut vz = 0.0_f64;
        let accel_s0 = 0.13 * 0.98;
        let accel_s2 = 0.13 * 1.4 * 0.98;

        for _ in 0..4 {
            vz += accel_s0;
            z += vz;
            vz *= 0.546;
            client.send_position_and_look(lane_x, 4.0, z, 0.0, 0.0, true).await?;
            tokio::time::sleep(Duration::from_millis(52)).await;
        }

        // Apply Speed II (effect 1, amp 1, 200 ticks) while client STILL runs at Speed 0 for 3 ticks (1 RTT)!
        handle.add_potion_effect(uuid, 1, 1, 200);
        for _ in 0..3 {
            vz += accel_s0;
            z += vz;
            vz *= 0.546;
            client.send_position_and_look(lane_x, 4.0, z, 0.0, 0.0, true).await?;
            tokio::time::sleep(Duration::from_millis(52)).await;
        }
        let _ = client.collect_for(Duration::from_millis(30), true).await?;

        // Now client receives Speed II and sprints at full Speed II (1.4x) for 8 ticks!
        for _ in 0..8 {
            vz += accel_s2;
            z += vz;
            vz *= 0.546;
            client.send_position_and_look(lane_x, 4.0, z, 0.0, 0.0, true).await?;
            tokio::time::sleep(Duration::from_millis(52)).await;
        }

        // 180° Self-Pot Flick: flick yaw 0 -> 180°, pitch 85°, splash Healing II at feet while coasting
        // forward 1 tick (release W) + 1 tick backward walk (S, accel_walk_s2 = 0.1 * 1.4 * 0.98),
        // then flick back to yaw 0° and resume Speed II sprint!
        client.send_position_and_look(lane_x, 4.0, z + vz, 180.0, 85.0, true).await?;
        client.send_use_item_with_look(Some(splash_heal), 180.0, 85.0).await?;
        z += vz;
        vz *= 0.546;
        tokio::time::sleep(Duration::from_millis(52)).await;

        client
            .send_entity_action(eid, EntityActionKind::StopSprinting, 0)
            .await?;
        vz += 0.1 * 1.4 * 0.98; // walking backward (holding S while facing 180° -> +Z!)
        z += vz;
        vz *= 0.546;
        client.send_position_and_look(lane_x, 4.0, z, 180.0, 85.0, true).await?;
        tokio::time::sleep(Duration::from_millis(52)).await;

        client
            .send_entity_action(eid, EntityActionKind::StartSprinting, 0)
            .await?;
        for _ in 0..4 {
            vz += accel_s2;
            z += vz;
            vz *= 0.546;
            client.send_position_and_look(lane_x, 4.0, z, 0.0, 0.0, true).await?;
            tokio::time::sleep(Duration::from_millis(52)).await;
        }

        // Speed II Expiry (1-RTT dual state): server removes Speed II while client moves 2 ticks at Speed II
        // before receiving RemoveEntityEffect, then smoothly transitions to Speed 0!
        handle.remove_potion_effect(uuid, 1);
        for _ in 0..2 {
            vz += accel_s2;
            z += vz;
            vz *= 0.546;
            client.send_position_and_look(lane_x, 4.0, z, 0.0, 0.0, true).await?;
            tokio::time::sleep(Duration::from_millis(52)).await;
        }
        let _ = client.collect_for(Duration::from_millis(30), true).await?;
        for _ in 0..6 {
            vz += accel_s0;
            z += vz;
            vz *= 0.546;
            client.send_position_and_look(lane_x, 4.0, z, 0.0, 0.0, true).await?;
            tokio::time::sleep(Duration::from_millis(52)).await;
        }
        client
            .send_entity_action(eid, EntityActionKind::StopSprinting, 0)
            .await?;
        assert_zero_violations(
            &v_log,
            uuid,
            ver,
            "NoDebuff Speed II 1-RTT transition + 180° self-pot flick + Speed II expiry",
        );

        // --- 3B. Food `20 -> 19` 1-RTT Grace + Steak Consumption Finish (`EntityStatus(9)`) ---
        let steak = ItemStack::new(364, 8, 0);
        handle.set_player_slot(uuid, 36, Some(steak.clone()));
        handle.set_health(uuid, 20.0, 20);
        teleport_ground_active(
            &mut client,
            &handle,
            uuid,
            Location::new(lane_x, 4.0, 30.5, 0.0, 0.0, true),
        )
        .await?;
        clear_violations_for(&v_log, uuid);

        // Cross 20 -> 19 (triggers `on_food_crossed_eat_threshold`), client still sees food == 20
        // and right-clicks Steak while walking normally for 3 ticks -> MUST NOT arm NoSlow!
        handle.set_health(uuid, 20.0, 19);
        client.send_use_item(Some(steak.clone())).await?;
        let mut sz = 30.5_f64;
        let mut svz = 0.0_f64;
        for _ in 0..3 {
            svz += 0.098;
            sz += svz;
            svz *= 0.546;
            client.send_position_and_look(lane_x, 4.0, sz, 0.0, 0.0, true).await?;
            tokio::time::sleep(Duration::from_millis(52)).await;
        }
        // Release and wait for food=19 to sync, then eat Steak cleanly for 32 ticks at 0.2x speed
        // until server emits EntityStatus(9), then immediately sprint away!
        client.send_digging(5, BlockPos::new(0, 0, 0), 0).await?;
        let _ = client.collect_for(Duration::from_millis(80), true).await?;
        handle.set_health(uuid, 20.0, 16);
        let _ = client.collect_for(Duration::from_millis(40), true).await?;
        client.send_use_item(Some(steak.clone())).await?;

        let mut saw_eat_finish = false;
        let mut ez = sz;
        let mut evz = 0.0_f64;
        for tick in 0..38 {
            evz += 0.1 * 0.98 * 0.2; // authentic 0.2x eating walk speed
            ez += evz;
            evz *= 0.546;
            client.send_position_and_look(lane_x, 4.0, ez, 0.0, 0.0, true).await?;
            let pkts = client.collect_for(Duration::from_millis(52), true).await?;
            if pkts
                .iter()
                .any(|p| matches!(p, PlayClientbound::EntityStatus { status: 9, .. }))
            {
                saw_eat_finish = true;
                if tick >= 30 {
                    break;
                }
            }
        }
        assert!(
            saw_eat_finish,
            "[{ver}] eating Steak for 32+ ticks must emit EntityStatus(9)"
        );
        // Immediately sprint away on the tick Steak finishes!
        client
            .send_entity_action(eid, EntityActionKind::StartSprinting, 0)
            .await?;
        for _ in 0..5 {
            evz += accel_s0;
            ez += evz;
            evz *= 0.546;
            client.send_position_and_look(lane_x, 4.0, ez, 0.0, 0.0, true).await?;
            tokio::time::sleep(Duration::from_millis(52)).await;
        }
        client
            .send_entity_action(eid, EntityActionKind::StopSprinting, 0)
            .await?;
        assert_zero_violations(
            &v_log,
            uuid,
            ver,
            "food 20->19 eat-threshold grace + Steak EntityStatus(9) finish -> immediate sprint",
        );

        // --- 4A. Rapid 2-Hit Combo KB (Rod -> Immediate Sword 2 ticks later) ---
        teleport_ground_active(
            &mut client,
            &handle,
            uuid,
            Location::new(lane_x, 4.0, 50.5, 0.0, 0.0, true),
        )
        .await?;
        clear_violations_for(&v_log, uuid);

        // KB1: Fishing rod knockback
        let (kb1_vx, kb1_vy, kb1_vz) = (0.0, 0.36, 0.42);
        handle.apply_velocity(uuid, kb1_vx, kb1_vy, kb1_vz);
        let (_, _) = client
            .recv_until(Duration::from_secs(2), true, |p| {
                matches!(p, PlayClientbound::EntityVelocity { .. }).then_some(())
            })
            .await
            .context("expected KB1 EntityVelocity")?;

        let mut ky = 4.0_f64;
        let mut kz = 50.5_f64;
        let mut kvy = quantize_vel(kb1_vy);
        let mut kvz = quantize_vel(kb1_vz);

        // Move 2 ticks under KB1!
        for t in 0..2 {
            ky += kvy;
            kz += kvz;
            client.send_position(lane_x, ky, kz, false).await?;
            tokio::time::sleep(Duration::from_millis(52)).await;
            kvy = (kvy - 0.08) * 0.9800000190734863;
            kvz *= if t == 0 { 0.546 } else { 0.91 };
        }

        // Immediately apply KB2 (sprint sword hit 2 ticks later!) while still airborne under KB1!
        let (kb2_vx, kb2_vy, kb2_vz) = (0.0, 0.40, 0.85);
        handle.apply_velocity(uuid, kb2_vx, kb2_vy, kb2_vz);
        let (_, _) = client
            .recv_until(Duration::from_secs(2), true, |p| {
                matches!(p, PlayClientbound::EntityVelocity { .. }).then_some(())
            })
            .await
            .context("expected KB2 EntityVelocity")?;

        kvy = quantize_vel(kb2_vy);
        kvz = quantize_vel(kb2_vz);
        for _ in 0..20 {
            if kvy.abs() < 0.005 {
                kvy = 0.0;
            }
            if kvz.abs() < 0.005 {
                kvz = 0.0;
            }
            ky += kvy;
            kz += kvz;
            let on_g = ky <= 4.0 && kvy < 0.0;
            if on_g {
                ky = 4.0;
            }
            client.send_position(lane_x, ky, kz, on_g).await?;
            tokio::time::sleep(Duration::from_millis(52)).await;
            if on_g {
                break;
            }
            kvy = (kvy - 0.08) * 0.9800000190734863;
            kvz *= 0.91;
        }
        let _ = client.collect_for(Duration::from_millis(80), true).await?;
        assert_zero_violations(
            &v_log,
            uuid,
            ver,
            "rapid 2-hit combo KB (Rod -> immediate Sword 2 ticks later)",
        );

        // --- 4B. Cancelled Melee Attack (`clear_must_attack_slow`) -> Zero KeepSprint FP! ---
        teleport_ground_active(
            &mut client,
            &handle,
            uuid,
            Location::new(-10.5, 4.0, -0.5, 0.0, 0.0, true),
        )
        .await?;
        clear_violations_for(&v_log, uuid);

        client
            .send_entity_action(eid, EntityActionKind::StartSprinting, 0)
            .await?;
        let mut az = -0.5_f64;
        let mut avz = 0.0_f64;
        for tick in 0..6 {
            if tick == 2 || tick == 4 {
                // Attack dummy while sprinting; PlayerDamageEvent is cancelled -> clear_must_attack_slow!
                client.send_animation().await?;
                client
                    .send_use_entity(dummy_eid, UseEntityAction::Attack)
                    .await?;
            }
            avz += accel_s0;
            az += avz;
            avz *= 0.546;
            client.send_position_and_look(-10.5, 4.0, az, 0.0, 0.0, true).await?;
            tokio::time::sleep(Duration::from_millis(52)).await;
        }
        client
            .send_entity_action(eid, EntityActionKind::StopSprinting, 0)
            .await?;
        assert_zero_violations(
            &v_log,
            uuid,
            ver,
            "cancelled melee attacks while sprinting (clear_must_attack_slow)",
        );

        // --- 4C. 26.4.1 `StartSprinting` arriving while `sneaking == true` before `StopSneaking` ---
        if ver.protocol >= 771 {
            teleport_ground_active(
                &mut client,
                &handle,
                uuid,
                Location::new(lane_x, 4.0, 80.5, 0.0, 0.0, true),
            )
            .await?;
            clear_violations_for(&v_log, uuid);
            client
                .send_entity_action(eid, EntityActionKind::StartSneaking, 0)
                .await?;
            tokio::time::sleep(Duration::from_millis(52)).await;
            // Send StartSprinting BEFORE StopSneaking (independent PlayerInput vs PlayerCommand ordering!)
            client
                .send_entity_action(eid, EntityActionKind::StartSprinting, 0)
                .await?;
            client
                .send_entity_action(eid, EntityActionKind::StopSneaking, 0)
                .await?;
            let mut rz = 80.5_f64;
            let mut rvz = 0.0_f64;
            for _ in 0..8 {
                rvz += accel_s0;
                rz += rvz;
                rvz *= 0.546;
                client.send_position_and_look(lane_x, 4.0, rz, 0.0, 0.0, true).await?;
                tokio::time::sleep(Duration::from_millis(52)).await;
            }
            client
                .send_entity_action(eid, EntityActionKind::StopSprinting, 0)
                .await?;
            assert_zero_violations(
                &v_log,
                uuid,
                ver,
                "26.4.1 StartSprinting arriving before StopSneaking",
            );
        }

        client.disconnect().await?;
    }

    dummy.disconnect().await?;
    server.shutdown();
    server.wait_stopped().await;
    Ok(())
}

/// Scenario 5: True Positives MUST STILL BE CAUGHT cleanly across `1.8.9`, `1.21.4`, and `26.4.1`:
/// - Genuine `+30%` flat Speed hack -> `Speed` violation.
/// - Genuine mid-air Fly hover -> `Fly` violation.
/// - Genuine `DeepPhase` walking straight through an unbroken solid stone wall -> `Phase` violation.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn true_positives_speed_fly_and_deep_phase_still_caught_e2e() -> anyhow::Result<()> {
    let (server, v_log) = start_default_ac_server(true)?;
    let addr = server.local_addr();
    let handle = server.server_handle();

    // Solid 2-block-high unbroken stone wall at z = 25 across x = -5..=40 for DeepPhase test.
    for x in -5..=40 {
        handle.set_block(BlockPos::new(x, 4, 25), BlockState::new(block::STONE, 0))?;
        handle.set_block(BlockPos::new(x, 5, 25), BlockState::new(block::STONE, 0))?;
    }

    for (idx, ver) in VERSIONS.into_iter().enumerate() {
        let lane_x = (idx as f64) * 10.0 + 0.5;

        // 1. Genuine +30% flat Speed hack (0.365 b/t flat sprint with NO Speed potion)
        {
            let (mut cheater, uuid, eid) =
                login_active(addr, ver, &format!("SpeedHack{idx}"), &handle).await?;
            teleport_ground_active(
                &mut cheater,
                &handle,
                uuid,
                Location::new(lane_x, 4.0, 0.5, 0.0, 0.0, true),
            )
            .await?;
            clear_violations_for(&v_log, uuid);

            cheater
                .send_entity_action(eid, EntityActionKind::StartSprinting, 0)
                .await?;
            let mut z = 0.5_f64;
            for _ in 0..14 {
                z += 0.365; // +30% over vanilla 0.2806 flat sprint!
                if cheater
                    .send_position_and_look(lane_x, 4.0, z, 0.0, 0.0, true)
                    .await
                    .is_err()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(52)).await;
                if has_check_violation(&v_log, uuid, CheckType::Speed) {
                    break;
                }
            }
            assert!(
                has_check_violation(&v_log, uuid, CheckType::Speed),
                "[{ver}] genuine +30% flat Speed hack MUST trigger Speed violation, got: {:?}",
                violations_for(&v_log, uuid)
            );
            let _ = cheater.disconnect().await;
        }

        // 2. Genuine mid-air Fly hover
        {
            let (mut flyer, uuid, _eid) =
                login_active(addr, ver, &format!("FlyHack{idx}"), &handle).await?;
            teleport_ground_active(
                &mut flyer,
                &handle,
                uuid,
                Location::new(lane_x + 3.0, 4.0, 0.5, 0.0, 0.0, true),
            )
            .await?;
            clear_violations_for(&v_log, uuid);

            // Jump up 2 ticks, then hover flat at y = 4.7532!
            let mut y = 4.0_f64;
            let mut vy = 0.42_f64;
            for _ in 0..2 {
                y += vy;
                flyer.send_position(lane_x + 3.0, y, 0.5, false).await?;
                tokio::time::sleep(Duration::from_millis(52)).await;
                vy = (vy - 0.08) * 0.9800000190734863;
            }
            for step in 1..=10 {
                if flyer
                    .send_position(lane_x + 3.0, y, 0.5 + (step as f64) * 0.12, false)
                    .await
                    .is_err()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(52)).await;
                if has_check_violation(&v_log, uuid, CheckType::Fly) {
                    break;
                }
            }
            assert!(
                has_check_violation(&v_log, uuid, CheckType::Fly),
                "[{ver}] genuine mid-air Fly hover MUST trigger Fly violation, got: {:?}",
                violations_for(&v_log, uuid)
            );
            let _ = flyer.disconnect().await;
        }

        // 3. Genuine DeepPhase walking straight through an unbroken solid stone wall at z = 25
        {
            let (mut phaser, uuid, _eid) =
                login_active(addr, ver, &format!("PhaseHack{idx}"), &handle).await?;
            teleport_ground_active(
                &mut phaser,
                &handle,
                uuid,
                Location::new(lane_x, 4.0, 24.5, 0.0, 0.0, true),
            )
            .await?;
            clear_violations_for(&v_log, uuid);

            // Walk straight into & through the unbroken solid stone wall at z=[25.0, 26.0]
            for &pz in &[24.85, 25.10, 25.35, 25.60, 25.85, 26.15] {
                if phaser.send_position(lane_x, 4.0, pz, true).await.is_err() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(52)).await;
                if has_check_violation(&v_log, uuid, CheckType::Phase) {
                    break;
                }
            }
            assert!(
                has_check_violation(&v_log, uuid, CheckType::Phase),
                "[{ver}] genuine DeepPhase through unbroken solid stone wall MUST trigger Phase violation, got: {:?}",
                violations_for(&v_log, uuid)
            );
            let _ = phaser.disconnect().await;
        }
    }

    server.shutdown();
    server.wait_stopped().await;
    Ok(())
}
