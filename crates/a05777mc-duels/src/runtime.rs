//! Core Duels runtime: matchmaking queues, challenges, match lifecycle, Classic fire rules,
//! NoDebuff Ender Pearl cooldown & physics, 2v2 spectator elimination, scoreboard, and rollback.

use crate::config::{ArenaTemplateConfig, DuelsConfig};
use crate::i18n;
use crate::kit::{
    count_remaining_splash_heals, prepare_player_for_duel, DuelMode, DuelTeam, QueueKey, TeamSize,
    BLOCK_FIRE, HOTBAR_START, ITEM_BOW, ITEM_ENDER_PEARL, ITEM_FISHING_ROD, ITEM_FLINT_AND_STEEL,
    ITEM_POTION,
};
use crate::match_state::{
    DuelMatch, MatchId, MatchParticipant, MatchPhase, PendingChallenge, PendingRespawnTarget,
};
use crate::pearl::{despawn_pearls, spawn_duel_pearl, tick_match_pearls, PearlImpact, PARTICLE_PORTAL};
use crate::pool::ArenaPool;
use crate::stats::DuelsStorage;
use a05777mc_bedwars_api::BedwarsApi;
use a05777mc_plugin::{
    AuthApi, BlockBreakEvent, BlockPlaceEvent, DamageCause, PlayerDamageEvent, PlayerDeathEvent,
    PlayerDropItemEvent, PlayerInteractEvent, PlayerItemConsumeEvent, PlayerMoveEvent,
    PlayerRespawnEvent, PlayerShootBowEvent, ServerHandle, ServiceRegistry,
};
use a05777mc_types::{BlockPos, BlockState, ChatComponent, EntityId, GameMode, Location};
use dashmap::DashMap;
use parking_lot::{Mutex, RwLock};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;
use uuid::Uuid;

/// Runtime handle for the spawned Duels Lobby NPC and its floating hologram.
#[derive(Clone, Debug)]
pub struct SpawnedDuelsNpc {
    pub id: String,
    pub world: String,
    pub entity_id: EntityId,
    pub location: Location,
    pub look_at_players: bool,
    pub hologram_entity_ids: Vec<EntityId>,
    pub last_rendered_lines: Vec<String>,
    pub last_yaw_byte: i8,
    pub last_pitch_byte: i8,
}

#[derive(Default)]
pub(crate) struct DuelsEngineState {
    pub tick: u64,
    pub next_match_id: MatchId,
    pub pool: ArenaPool,
    pub queues: HashMap<QueueKey, VecDeque<(Uuid, String)>>,
    pub player_queue: HashMap<Uuid, QueueKey>,
    pub matches: HashMap<MatchId, DuelMatch>,
    pub player_match: HashMap<Uuid, MatchId>,
    pub spectator_match: HashMap<Uuid, MatchId>,
    pub world_match: HashMap<String, MatchId>,
    pub challenges: Vec<PendingChallenge>,
    pub pending_respawn: HashMap<Uuid, PendingRespawnTarget>,
}

/// Shared thread-safe runtime powering [`crate::DuelsPlugin`].
pub struct DuelsRuntime {
    pub config: RwLock<DuelsConfig>,
    pub config_path: RwLock<Option<PathBuf>>,
    pub storage: Arc<DuelsStorage>,
    pub(crate) state: Mutex<DuelsEngineState>,
    pub open_selectors: RwLock<HashSet<Uuid>>,
    pub last_scoreboard: DashMap<Uuid, (String, Vec<String>)>,
    /// Reference-counted guard suppressing self-initiated `PlayerWorldChangeEvent` forfeit checks.
    pending_transfers: DashMap<Uuid, u32>,
    pub lobby_npc: RwLock<Option<SpawnedDuelsNpc>>,
    pub npc_click_cooldowns: Mutex<HashMap<Uuid, Instant>>,
    pub(crate) npc_lifecycle_lock: Mutex<()>,
}

impl DuelsRuntime {
    pub fn new(config: DuelsConfig, config_path: Option<PathBuf>, storage: Arc<DuelsStorage>) -> Self {
        Self {
            config: RwLock::new(config),
            config_path: RwLock::new(config_path),
            storage,
            state: Mutex::new(DuelsEngineState {
                next_match_id: 1,
                ..Default::default()
            }),
            open_selectors: RwLock::new(HashSet::new()),
            last_scoreboard: DashMap::new(),
            pending_transfers: DashMap::new(),
            lobby_npc: RwLock::new(None),
            npc_click_cooldowns: Mutex::new(HashMap::new()),
            npc_lifecycle_lock: Mutex::new(()),
        }
    }

    /// Returns `true` if `AuthApi` reports `uuid` as locked (unauthenticated).
    pub fn is_auth_locked(services: &ServiceRegistry, uuid: Uuid) -> bool {
        services
            .get::<Arc<dyn AuthApi>>()
            .is_some_and(|auth| auth.is_locked(uuid))
    }

    /// Returns `true` if `BedwarsApi` reports `uuid` as currently in a BedWars arena.
    pub fn is_in_bedwars(services: &ServiceRegistry, uuid: Uuid) -> bool {
        services
            .get::<Arc<dyn BedwarsApi>>()
            .is_some_and(|bw| bw.player_arena(uuid).is_some())
    }

    /// Returns `true` if `uuid` is currently a participant in a `Countdown` or `Active` duel.
    pub fn is_in_active_or_countdown_duel(&self, uuid: Uuid) -> bool {
        let st = self.state.lock();
        let Some(&mid) = st.player_match.get(&uuid) else {
            return false;
        };
        st.matches
            .get(&mid)
            .is_some_and(|m| m.phase.is_in_progress())
    }

    /// Returns `true` if `uuid` is currently a participant in any duel phase (`Countdown`/`Active`/`Ending`).
    pub fn is_in_any_duel(&self, uuid: Uuid) -> bool {
        self.state.lock().player_match.contains_key(&uuid)
    }

    /// Returns the queue bucket `uuid` is currently waiting in, if any.
    pub fn player_queue(&self, uuid: Uuid) -> Option<QueueKey> {
        self.state.lock().player_queue.get(&uuid).copied()
    }

    /// Returns `(total_playing, total_queued)` across all modes.
    pub fn live_counts(&self) -> (usize, usize) {
        let st = self.state.lock();
        let playing: usize = st
            .matches
            .values()
            .filter(|m| !m.phase.is_ending())
            .map(|m| m.participants.len())
            .sum();
        let queued = st.player_queue.len();
        (playing, queued)
    }

    /// Returns `(playing_in_bucket, queued_in_bucket)` for a specific `(DuelMode, TeamSize)`.
    pub fn bucket_counts(&self, key: QueueKey) -> (usize, usize) {
        let st = self.state.lock();
        let playing: usize = st
            .matches
            .values()
            .filter(|m| !m.phase.is_ending() && m.mode == key.mode && m.team_size == key.size)
            .map(|m| m.participants.len())
            .sum();
        let queued = st.queues.get(&key).map_or(0, VecDeque::len);
        (playing, queued)
    }

    /// Returns the current world name of the match `uuid` is participating in, if any.
    pub fn player_match_world(&self, uuid: Uuid) -> Option<String> {
        let st = self.state.lock();
        let mid = *st.player_match.get(&uuid)?;
        st.matches.get(&mid).map(|m| m.world_name.clone())
    }

    /// Returns current arena pool instances snapshot (useful for diagnostics & tests).
    pub fn pool_world_names(&self) -> Vec<String> {
        self.state
            .lock()
            .pool
            .instances()
            .iter()
            .map(|i| i.world_name.clone())
            .collect()
    }

    /// Returns `true` if `world_name` is currently marked `in_use` in the arena pool.
    pub fn is_pool_world_in_use(&self, world_name: &str) -> bool {
        self.state
            .lock()
            .pool
            .instances()
            .iter()
            .any(|i| i.world_name == world_name && i.in_use)
    }

    /// Pre-warms pooled arena worlds for all templates present on disk.
    pub fn prewarm_arenas(&self, server: &dyn ServerHandle) -> usize {
        let cfg = self.config.read().clone();
        let mut st = self.state.lock();
        let tick = st.tick;
        st.pool
            .prewarm(server, &cfg.arenas, cfg.warm_instances_per_map, tick)
    }

    fn begin_internal_transfer(&self, uuid: Uuid) {
        self.pending_transfers
            .entry(uuid)
            .and_modify(|c| *c = c.saturating_add(1))
            .or_insert(1);
    }

    fn end_internal_transfer(&self, uuid: Uuid) {
        let remove = if let Some(mut entry) = self.pending_transfers.get_mut(&uuid) {
            if *entry <= 1 {
                true
            } else {
                *entry -= 1;
                false
            }
        } else {
            false
        };
        if remove {
            self.pending_transfers.remove(&uuid);
        }
    }

    fn is_internal_transfer(&self, uuid: Uuid) -> bool {
        self.pending_transfers
            .get(&uuid)
            .is_some_and(|c| *c > 0)
    }

    fn lobby_destination(&self, server: &dyn ServerHandle) -> (String, Location) {
        let cfg = self.config.read();
        let world = cfg.lobby_world.clone();
        let loc = server
            .world_spawn_location(&world)
            .unwrap_or_else(|| cfg.lobby_spawn.to_location());
        (world, loc)
    }

    /// Cleans all duel combat state and transfers `uuid` safely back to `lobby_world`.
    pub fn return_player_to_lobby(&self, server: &dyn ServerHandle, uuid: Uuid) {
        let (lobby_world, lobby_spawn) = self.lobby_destination(server);
        self.state.lock().pending_respawn.remove(&uuid);
        self.last_scoreboard.remove(&uuid);
        self.reset_player_for_lobby(server, uuid);

        if server.get_player(uuid).is_none() {
            return;
        }
        server.anticheat_exempt_ticks(uuid, 40);
        if server.player_world(uuid).as_deref() != Some(lobby_world.as_str()) {
            self.begin_internal_transfer(uuid);
            let _ = server.transfer_player_world(uuid, &lobby_world, lobby_spawn);
            self.end_internal_transfer(uuid);
        } else {
            let _ = server.teleport_player(uuid, lobby_spawn);
        }
    }

    fn reset_player_for_lobby(&self, server: &dyn ServerHandle, uuid: Uuid) {
        server.set_health(uuid, 20.0, 20);
        server.set_food_saturation(uuid, 20.0);
        server.set_hunger_drain(uuid, false);
        server.set_fire_ticks(uuid, 0);
        server.clear_potion_effects(uuid);
        server.set_experience(uuid, 0.0, 0, 0);
        server.clear_inventory(uuid);
        let _ = server.set_gamemode(uuid, GameMode::Adventure);
        server.clear_sidebar_scoreboard(uuid);
    }

    fn clean_unmanaged_duel_exit(&self, server: &dyn ServerHandle, uuid: Uuid) {
        self.last_scoreboard.remove(&uuid);
        server.clear_inventory(uuid);
        server.clear_potion_effects(uuid);
        server.set_fire_ticks(uuid, 0);
        server.set_hunger_drain(uuid, false);
        server.set_experience(uuid, 0.0, 0, 0);
        server.clear_sidebar_scoreboard(uuid);
        if server
            .get_player(uuid)
            .is_some_and(|p| matches!(p.gamemode, GameMode::Spectator | GameMode::Survival))
        {
            let _ = server.set_gamemode(uuid, GameMode::Adventure);
        }
    }

    // ---- Matchmaking & Queueing ----

    /// Adds `uuid` to the requested `(DuelMode, TeamSize)` queue and starts a match immediately
    /// when enough players have queued.
    pub fn enqueue_player(
        &self,
        server: &dyn ServerHandle,
        services: &ServiceRegistry,
        uuid: Uuid,
        key: QueueKey,
    ) {
        let lang = server.language();
        if Self::is_auth_locked(services, uuid) {
            let _ = server.send_message(uuid, i18n::err_auth_locked(lang));
            return;
        }
        if Self::is_in_bedwars(services, uuid) {
            let _ = server.send_message(uuid, i18n::err_in_bedwars(lang));
            return;
        }
        let Some(player) = server.get_player(uuid) else {
            return;
        };

        // If spectating a duel, exit spectator mode cleanly before queueing.
        if self.is_spectating(uuid) {
            self.stop_spectating(server, uuid, false);
        }

        let cfg = self.config.read().clone();
        let launch: Option<MatchLaunchPlan> = {
            let mut guard = self.state.lock();
            let st = &mut *guard;
            if st.player_match.contains_key(&uuid) {
                drop(guard);
                let _ = server.send_message(uuid, i18n::err_already_in_duel(lang));
                return;
            }
            if st.player_queue.get(&uuid) == Some(&key) {
                let len = st.queues.get(&key).map_or(1, VecDeque::len);
                drop(guard);
                let _ = server.send_message(
                    uuid,
                    i18n::info_queued(lang, key, len, key.size.total_players()),
                );
                return;
            }
            // Leave any previous queue bucket first.
            remove_from_queue_locked(st, uuid);

            {
                let q = st.queues.entry(key).or_default();
                q.push_back((uuid, player.username.clone()));
                st.player_queue.insert(uuid, key);

                // Prune stale/offline/locked/BedWars entries from this bucket before matching.
                let mut valid = VecDeque::new();
                while let Some((pid, pname)) = q.pop_front() {
                    if server.get_player(pid).is_some()
                        && !Self::is_auth_locked(services, pid)
                        && !Self::is_in_bedwars(services, pid)
                        && !st.player_match.contains_key(&pid)
                    {
                        valid.push_back((pid, pname));
                    } else {
                        st.player_queue.remove(&pid);
                    }
                }
                *q = valid;
            }

            let needed = key.size.total_players();
            let cur_len = st.queues.get(&key).map_or(0, VecDeque::len);
            if cur_len >= needed {
                let mut picked = Vec::with_capacity(needed);
                {
                    let q = st.queues.entry(key).or_default();
                    for _ in 0..needed {
                        if let Some((pid, pname)) = q.pop_front() {
                            st.player_queue.remove(&pid);
                            picked.push((pid, pname));
                        }
                    }
                }
                let per_team = key.size.players_per_team();
                let team_a = picked[..per_team].to_vec();
                let team_b = picked[per_team..].to_vec();

                match create_match_locked(st, server, &cfg, key.mode, key.size, team_a, team_b) {
                    Ok(plan) => Some(plan),
                    Err(err) => {
                        // Return players to front of queue if pool is temporarily full.
                        let q = st.queues.entry(key).or_default();
                        for entry in picked.into_iter().rev() {
                            st.player_queue.insert(entry.0, key);
                            q.push_front(entry);
                        }
                        drop(guard);
                        let _ = server.send_message(
                            uuid,
                            i18n::msg(
                                lang,
                                format!("§c暂时没有可用的竞技场实例：{err}"),
                                format!("§cNo duel arena instance available: {err}"),
                            ),
                        );
                        return;
                    }
                }
            } else {
                drop(guard);
                let _ = server.send_message(uuid, i18n::info_queued(lang, key, cur_len, needed));
                self.refresh_npc_hologram(server);
                return;
            }
        };

        if let Some(plan) = launch {
            self.execute_match_launch(server, plan);
            self.refresh_npc_hologram(server);
        }
    }

    /// Removes `uuid` from any Duels matchmaking queue. Returns the queue key removed, if any.
    pub fn dequeue_player(&self, uuid: Uuid) -> Option<QueueKey> {
        let mut st = self.state.lock();
        remove_from_queue_locked(&mut st, uuid)
    }

    /// Handles `/duel leave` (leave queue, stop spectating, or forfeit/exit duel).
    pub fn handle_leave(&self, server: &dyn ServerHandle, uuid: Uuid) {
        let lang = server.language();
        if let Some(key) = self.dequeue_player(uuid) {
            self.state.lock().pending_respawn.remove(&uuid);
            let _ = server.send_message(uuid, i18n::info_left_queue(lang, key));
            self.refresh_npc_hologram(server);
            return;
        }
        if self.is_spectating(uuid) {
            self.state.lock().pending_respawn.remove(&uuid);
            self.stop_spectating(server, uuid, true);
            return;
        }

        enum MatchLeaveKind {
            None,
            /// Alive participant during Countdown/Active -> forfeit + remove + return to lobby.
            ForfeitActive,
            /// Already eliminated (`!alive`) during Active or any participant during Ending -> exit immediately.
            ExitNow { in_ending: bool },
        }

        let leave_kind = {
            let mut guard = self.state.lock();
            let st = &mut *guard;
            st.pending_respawn.remove(&uuid);
            if let Some(&mid) = st.player_match.get(&uuid) {
                if let Some(m) = st.matches.get_mut(&mid) {
                    if m.phase.is_in_progress() {
                        if m.participant(uuid).is_some_and(|p| p.alive) {
                            MatchLeaveKind::ForfeitActive
                        } else {
                            // Eliminated 2v2 teammate spectating surviving teammate:
                            // keep participant entry in `m.participants` for fair post-match ELO,
                            // but detach from `st.player_match` so the player can return immediately.
                            st.player_match.remove(&uuid);
                            MatchLeaveKind::ExitNow { in_ending: false }
                        }
                    } else {
                        // In Ending phase: remove and return immediately.
                        m.participants.retain(|p| p.uuid != uuid);
                        st.player_match.remove(&uuid);
                        MatchLeaveKind::ExitNow { in_ending: true }
                    }
                } else {
                    st.player_match.remove(&uuid);
                    MatchLeaveKind::None
                }
            } else {
                MatchLeaveKind::None
            }
        };

        match leave_kind {
            MatchLeaveKind::ForfeitActive => {
                let _ = server.send_message(
                    uuid,
                    i18n::msg(lang, "§e你已认输并离开对局。", "§eYou forfeited the duel."),
                );
                self.eliminate_player(server, uuid, None, DamageCause::Custom, false);
                {
                    let mut st = self.state.lock();
                    st.player_match.remove(&uuid);
                    st.pending_respawn.remove(&uuid);
                }
                self.return_player_to_lobby(server, uuid);
                self.refresh_npc_hologram(server);
            }
            MatchLeaveKind::ExitNow { in_ending } => {
                self.return_player_to_lobby(server, uuid);
                if !in_ending {
                    let _ = server.send_message(
                        uuid,
                        i18n::msg(
                            lang,
                            "§e已退出决斗对局并返回大厅。",
                            "§eLeft the duel and returned to the lobby.",
                        ),
                    );
                }
                self.refresh_npc_hologram(server);
            }
            MatchLeaveKind::None => {
                let _ = server.send_message(uuid, i18n::err_not_in_queue_or_duel(lang));
            }
        }
    }

    // ---- 1v1 Direct Challenges ----

    pub fn send_challenge(
        &self,
        server: &dyn ServerHandle,
        services: &ServiceRegistry,
        sender_uuid: Uuid,
        target_name: &str,
        mode: DuelMode,
    ) {
        let lang = server.language();
        if Self::is_auth_locked(services, sender_uuid) {
            let _ = server.send_message(sender_uuid, i18n::err_auth_locked(lang));
            return;
        }
        if Self::is_in_bedwars(services, sender_uuid) {
            let _ = server.send_message(sender_uuid, i18n::err_in_bedwars(lang));
            return;
        }
        let Some(sender) = server.get_player(sender_uuid) else {
            return;
        };
        if self.is_in_any_duel(sender_uuid) {
            let _ = server.send_message(sender_uuid, i18n::err_already_in_duel(lang));
            return;
        }

        let Some(target) = server.get_player_by_name(target_name) else {
            let _ = server.send_message(
                sender_uuid,
                i18n::msg(
                    lang,
                    format!("§c未找到在线玩家：{target_name}"),
                    format!("§cPlayer not found: {target_name}"),
                ),
            );
            return;
        };
        if target.uuid == sender_uuid {
            let _ = server.send_message(
                sender_uuid,
                i18n::msg(lang, "§c你不能向自己发起决斗。", "§cYou cannot challenge yourself."),
            );
            return;
        }
        if Self::is_auth_locked(services, target.uuid) {
            let _ = server.send_message(
                sender_uuid,
                i18n::msg(
                    lang,
                    format!("§c玩家 {} 尚未完成登录。", target.username),
                    format!("§c{} has not logged in yet.", target.username),
                ),
            );
            return;
        }
        if Self::is_in_bedwars(services, target.uuid) {
            let _ = server.send_message(
                sender_uuid,
                i18n::err_target_in_bedwars(lang, &target.username),
            );
            return;
        }

        let challenge_timeout_secs = self.config.read().challenge_timeout_secs;
        let timeout_ticks = challenge_timeout_secs * 20;
        {
            let mut st = self.state.lock();
            if st.player_match.contains_key(&target.uuid) {
                drop(st);
                let _ = server.send_message(
                    sender_uuid,
                    i18n::msg(
                        lang,
                        format!("§c玩家 {} 当前正在决斗中。", target.username),
                        format!("§c{} is already in a duel.", target.username),
                    ),
                );
                return;
            }
            let now = st.tick;
            st.challenges.retain(|c| {
                c.expires_at_tick > now
                    && !(c.challenger == sender_uuid && c.target == target.uuid)
            });
            st.challenges.push(PendingChallenge {
                challenger: sender_uuid,
                challenger_name: sender.username.clone(),
                target: target.uuid,
                target_name: target.username.clone(),
                mode,
                expires_at_tick: now + timeout_ticks,
            });
        }

        let _ = server.send_message(
            sender_uuid,
            i18n::info_challenge_sent(lang, &target.username, mode, challenge_timeout_secs),
        );
        let _ = server.send_message(
            target.uuid,
            i18n::info_challenge_received(lang, &sender.username, mode),
        );
    }

    pub fn accept_challenge(
        &self,
        server: &dyn ServerHandle,
        services: &ServiceRegistry,
        target_uuid: Uuid,
        challenger_name: Option<&str>,
    ) {
        let lang = server.language();
        if Self::is_auth_locked(services, target_uuid) {
            let _ = server.send_message(target_uuid, i18n::err_auth_locked(lang));
            return;
        }
        if Self::is_in_bedwars(services, target_uuid) {
            let _ = server.send_message(target_uuid, i18n::err_in_bedwars(lang));
            return;
        }
        let Some(target) = server.get_player(target_uuid) else {
            return;
        };

        let cfg = self.config.read().clone();
        let (launch, detached_spectators): (MatchLaunchPlan, Vec<Uuid>) = {
            let mut st = self.state.lock();
            if st.player_match.contains_key(&target_uuid) {
                drop(st);
                let _ = server.send_message(target_uuid, i18n::err_already_in_duel(lang));
                return;
            }
            let now = st.tick;
            st.challenges.retain(|c| c.expires_at_tick > now);

            let idx = match challenger_name {
                Some(name) => st.challenges.iter().rposition(|c| {
                    c.target == target_uuid && c.challenger_name.eq_ignore_ascii_case(name)
                }),
                None => st.challenges.iter().rposition(|c| c.target == target_uuid),
            };
            let Some(idx) = idx else {
                drop(st);
                let _ = server.send_message(
                    target_uuid,
                    i18n::msg(
                        lang,
                        "§c没有找到待处理的决斗邀请。",
                        "§cNo pending duel request found.",
                    ),
                );
                return;
            };
            let challenge = st.challenges.remove(idx);

            let Some(challenger_snap) = server.get_player(challenge.challenger) else {
                drop(st);
                let _ = server.send_message(
                    target_uuid,
                    i18n::msg(
                        lang,
                        format!("§c发起者 {} 已离线。", challenge.challenger_name),
                        format!("§c{} is no longer online.", challenge.challenger_name),
                    ),
                );
                return;
            };
            if Self::is_auth_locked(services, challenge.challenger)
                || Self::is_in_bedwars(services, challenge.challenger)
                || st.player_match.contains_key(&challenge.challenger)
            {
                drop(st);
                let _ = server.send_message(
                    target_uuid,
                    i18n::msg(
                        lang,
                        format!("§c{} 当前无法开始决斗。", challenger_snap.username),
                        format!("§c{} is currently unavailable for a duel.", challenger_snap.username),
                    ),
                );
                return;
            }

            let plan = match create_match_locked(
                &mut st,
                server,
                &cfg,
                challenge.mode,
                TeamSize::OneVOne,
                vec![(challenge.challenger, challenger_snap.username)],
                vec![(target_uuid, target.username)],
            ) {
                Ok(plan) => plan,
                Err(err) => {
                    drop(st);
                    let _ = server.send_message(
                        target_uuid,
                        i18n::msg(
                            lang,
                            format!("§c无法启动竞技场：{err}"),
                            format!("§cFailed to allocate arena: {err}"),
                        ),
                    );
                    return;
                }
            };

            // Dequeue both players if either was waiting in a queue, and cleanly detach
            // BOTH challenger and target from any spectated match before launching.
            remove_from_queue_locked(&mut st, challenge.challenger);
            remove_from_queue_locked(&mut st, target_uuid);
            let mut detached = Vec::new();
            for uid in [challenge.challenger, target_uuid] {
                if let Some(old_mid) = st.spectator_match.remove(&uid) {
                    if let Some(old_m) = st.matches.get_mut(&old_mid) {
                        old_m.spectators.remove(&uid);
                    }
                    detached.push(uid);
                }
            }
            (plan, detached)
        };

        for uid in detached_spectators {
            self.last_scoreboard.remove(&uid);
            server.clear_sidebar_scoreboard(uid);
            server.clear_inventory(uid);
            server.clear_potion_effects(uid);
            server.set_fire_ticks(uid, 0);
            server.set_hunger_drain(uid, false);
            server.set_experience(uid, 0.0, 0, 0);
        }

        self.execute_match_launch(server, launch);
        self.refresh_npc_hologram(server);
    }

    pub fn decline_challenge(
        &self,
        server: &dyn ServerHandle,
        target_uuid: Uuid,
        challenger_name: Option<&str>,
    ) {
        let lang = server.language();
        let declined = {
            let mut st = self.state.lock();
            let now = st.tick;
            st.challenges.retain(|c| c.expires_at_tick > now);
            let idx = match challenger_name {
                Some(name) => st.challenges.iter().rposition(|c| {
                    c.target == target_uuid && c.challenger_name.eq_ignore_ascii_case(name)
                }),
                None => st.challenges.iter().rposition(|c| c.target == target_uuid),
            };
            idx.map(|i| st.challenges.remove(i))
        };

        let Some(ch) = declined else {
            let _ = server.send_message(
                target_uuid,
                i18n::msg(
                    lang,
                    "§c没有找到待处理的决斗邀请。",
                    "§cNo pending duel request found.",
                ),
            );
            return;
        };

        let _ = server.send_message(
            target_uuid,
            i18n::info_challenge_declined_target(lang, &ch.challenger_name),
        );
        if server.get_player(ch.challenger).is_some() {
            let _ = server.send_message(
                ch.challenger,
                i18n::info_challenge_declined_sender(lang, &ch.target_name),
            );
        }
    }

    // ---- Spectating ----

    pub fn is_spectating(&self, uuid: Uuid) -> bool {
        self.state.lock().spectator_match.contains_key(&uuid)
    }

    pub fn spectate_player(
        &self,
        server: &dyn ServerHandle,
        services: &ServiceRegistry,
        viewer_uuid: Uuid,
        target_name: &str,
    ) {
        let lang = server.language();
        if Self::is_auth_locked(services, viewer_uuid) {
            let _ = server.send_message(viewer_uuid, i18n::err_auth_locked(lang));
            return;
        }
        if Self::is_in_bedwars(services, viewer_uuid) {
            let _ = server.send_message(viewer_uuid, i18n::err_in_bedwars(lang));
            return;
        }

        let target_info = {
            let mut st = self.state.lock();
            if st.player_match.contains_key(&viewer_uuid) {
                drop(st);
                let _ = server.send_message(viewer_uuid, i18n::err_already_in_duel(lang));
                return;
            }
            let found = st.matches.values().find_map(|m| {
                if m.phase.is_ending() {
                    return None;
                }
                let matched_name = m
                    .participants
                    .iter()
                    .find(|p| p.username.eq_ignore_ascii_case(target_name))
                    .map(|p| p.username.clone())?;
                Some((
                    m.id,
                    m.world_name.clone(),
                    m.template.spectator_spawn.to_location(),
                    matched_name,
                ))
            });
            let Some((mid, world_name, spec_loc, matched_name)) = found else {
                drop(st);
                let _ = server.send_message(
                    viewer_uuid,
                    i18n::msg(
                        lang,
                        format!("§c未找到正在进行决斗的玩家：{target_name}"),
                        format!("§cNo active duel found for player: {target_name}"),
                    ),
                );
                return;
            };

            // Auto-dequeue if queued, and switch cleanly if already spectating another match.
            remove_from_queue_locked(&mut st, viewer_uuid);
            if let Some(old_mid) = st.spectator_match.insert(viewer_uuid, mid) {
                if old_mid != mid {
                    if let Some(old_m) = st.matches.get_mut(&old_mid) {
                        old_m.spectators.remove(&viewer_uuid);
                    }
                }
            }
            if let Some(m) = st.matches.get_mut(&mid) {
                m.spectators.insert(viewer_uuid);
            }
            (mid, world_name, spec_loc, matched_name)
        };

        let (mid, world_name, spec_loc, matched_name) = target_info;
        server.anticheat_exempt_ticks(viewer_uuid, 40);
        self.begin_internal_transfer(viewer_uuid);
        let transferred = server.transfer_player_world(viewer_uuid, &world_name, spec_loc);
        self.end_internal_transfer(viewer_uuid);
        if !transferred {
            let mut st = self.state.lock();
            st.spectator_match.remove(&viewer_uuid);
            if let Some(m) = st.matches.get_mut(&mid) {
                m.spectators.remove(&viewer_uuid);
            }
            return;
        }
        server.clear_inventory(viewer_uuid);
        server.clear_potion_effects(viewer_uuid);
        server.set_fire_ticks(viewer_uuid, 0);
        server.set_hunger_drain(viewer_uuid, false);
        server.set_experience(viewer_uuid, 0.0, 0, 0);
        server.set_health(viewer_uuid, 20.0, 20);
        let _ = server.set_gamemode(viewer_uuid, GameMode::Spectator);
        let _ = server.send_message(
            viewer_uuid,
            i18n::msg(
                lang,
                format!("§a正在观战 §f{matched_name} §a的决斗。输入 §e/duel leave §a退出观战。"),
                format!("§aNow spectating §f{matched_name}§a's duel. Run §e/duel leave §ato exit."),
            ),
        );
        self.refresh_match_scoreboards(server, mid);
    }

    pub fn stop_spectating(&self, server: &dyn ServerHandle, uuid: Uuid, notify: bool) {
        let removed = {
            let mut st = self.state.lock();
            let mid = st.spectator_match.remove(&uuid);
            if let Some(m_id) = mid {
                if let Some(m) = st.matches.get_mut(&m_id) {
                    m.spectators.remove(&uuid);
                }
            }
            mid.is_some()
        };
        if removed {
            self.return_player_to_lobby(server, uuid);
            if notify {
                let lang = server.language();
                let _ = server.send_message(
                    uuid,
                    i18n::msg(lang, "§e已退出决斗观战。", "§eStopped spectating the duel."),
                );
            }
        }
    }

    // ---- Match Execution & Elimination ----

    fn execute_match_launch(&self, server: &dyn ServerHandle, plan: MatchLaunchPlan) {
        let lang = server.language();
        let countdown_secs = self.config.read().countdown_secs;

        for &(uuid, spawn_loc) in &plan.transfers {
            self.open_selectors.write().remove(&uuid);
            server.anticheat_exempt_ticks(uuid, 40);
            self.begin_internal_transfer(uuid);
            let _ = server.transfer_player_world(uuid, &plan.world_name, spawn_loc);
            self.end_internal_transfer(uuid);
            prepare_player_for_duel(server, uuid, plan.mode);
            let _ = server.send_message(
                uuid,
                i18n::msg(
                    lang,
                    format!(
                        "§a对局开始！模式：§e{} {} §7| 地图：§f{}",
                        plan.mode.display_name(lang),
                        plan.team_size.label(),
                        plan.map_display_name
                    ),
                    format!(
                        "§aMatch starting! Mode: §e{} {} §7| Map: §f{}",
                        plan.mode.short_name(),
                        plan.team_size.label(),
                        plan.map_display_name
                    ),
                ),
            );
            let _ = server.send_title(
                uuid,
                Some(ChatComponent::from_legacy_str(&format!("§e§l{countdown_secs}"))),
                Some(ChatComponent::from_legacy_str(lang.tr(
                    "§7准备战斗...",
                    "§7Get ready to fight...",
                ))),
                0,
                22,
                5,
            );
            server.play_sound(uuid, "random.click", spawn_loc, 1.0, 1.0);
        }

        self.refresh_match_scoreboards(server, plan.match_id);
    }

    /// Idempotently eliminates `victim` from their current duel match.
    ///
    /// - In 2v2 when a teammate is still alive: moves `victim` to Spectator at `spectator_spawn`.
    /// - When a team has 0 alive players left: transitions match to `Ending`, calculates & persists
    ///   ELO, cleans up pearls/fire/XP/hunger drain, and sends post-match titles, sounds, and stats summary.
    /// - `record_respawn` MUST be `true` ONLY when triggered from an actual `PlayerDeathEvent`,
    ///   so non-death eliminations (`/duel leave`, void move, quit, world change) never leave stale
    ///   `pending_respawn` entries that could hijack another plugin's respawn.
    pub fn eliminate_player(
        &self,
        server: &dyn ServerHandle,
        victim: Uuid,
        killer_hint: Option<Uuid>,
        cause: DamageCause,
        record_respawn: bool,
    ) {
        let cfg = self.config.read().clone();
        let lang = server.language();

        enum EliminationOutcome {
            BecameSpectator {
                match_id: MatchId,
                world_name: String,
                spectator_spawn: Location,
                victim_name: String,
                killer_name: Option<String>,
                viewers: Vec<Uuid>,
            },
            MatchConcluded {
                match_id: MatchId,
                world_name: String,
                spectator_spawn: Location,
                mode: DuelMode,
                winning_team: Option<DuelTeam>,
                winners: Vec<(Uuid, String)>,
                losers: Vec<(Uuid, String)>,
                viewers: Vec<Uuid>,
                winner_hp_pots: Vec<(String, f32, usize)>,
                hits_summary: Vec<(String, u32)>,
            },
        }

        let outcome = {
            let mut guard = self.state.lock();
            let st = &mut *guard;
            let Some(&mid) = st.player_match.get(&victim) else {
                return;
            };
            let tick = st.tick;
            let Some(m) = st.matches.get_mut(&mid) else {
                return;
            };
            if !m.phase.is_in_progress() {
                return;
            }
            let Some(p_idx) = m.participants.iter().position(|p| p.uuid == victim) else {
                return;
            };
            if !m.participants[p_idx].alive {
                return;
            }

            m.participants[p_idx].alive = false;
            m.participants[p_idx].pearl_cooldown_ticks = 0;
            m.participants[p_idx].final_hp = 0.0;
            m.participants[p_idx].final_pots = 0;
            let victim_name = m.participants[p_idx].username.clone();
            let resolved_killer = killer_hint.or_else(|| {
                m.participants[p_idx]
                    .last_attacker
                    .and_then(|(att, t)| (tick.saturating_sub(t) <= 200).then_some(att))
            });
            let killer_name = resolved_killer.and_then(|k| {
                m.participants
                    .iter()
                    .find(|p| p.uuid == k)
                    .map(|p| p.username.clone())
            });

            // Despawn victim's in-flight pearls immediately.
            despawn_pearls(&m.world_name, &mut m.active_pearls, Some(victim), server);

            let alive_a = m.alive_count(DuelTeam::A);
            let alive_b = m.alive_count(DuelTeam::B);

            if alive_a > 0 && alive_b > 0 {
                // 2v2: match continues, eliminated player enters Spectator mode.
                let spec_spawn = m.template.spectator_spawn.to_location();
                let world_name = m.world_name.clone();
                let viewers = m.all_viewers();
                if record_respawn {
                    st.pending_respawn.insert(
                        victim,
                        PendingRespawnTarget::MatchSpectator {
                            world: world_name.clone(),
                            location: spec_spawn,
                        },
                    );
                }
                EliminationOutcome::BecameSpectator {
                    match_id: mid,
                    world_name,
                    spectator_spawn: spec_spawn,
                    victim_name,
                    killer_name,
                    viewers,
                }
            } else {
                // Match concluded!
                let winning_team = match (alive_a > 0, alive_b > 0) {
                    (true, false) => Some(DuelTeam::A),
                    (false, true) => Some(DuelTeam::B),
                    _ => None,
                };
                m.phase = MatchPhase::Ending {
                    ticks_remaining: cfg.ending_ticks(),
                    winning_team,
                };

                // Despawn ALL in-flight pearls & clear all cooldowns.
                despawn_pearls(&m.world_name, &mut m.active_pearls, None, server);
                for p in &mut m.participants {
                    p.pearl_cooldown_ticks = 0;
                    if p.alive {
                        p.final_hp = server.get_player(p.uuid).map_or(20.0, |s| s.health);
                        p.final_pots = if m.mode == DuelMode::NoDebuff {
                            count_remaining_splash_heals(server, p.uuid)
                        } else {
                            0
                        };
                    }
                }

                // Route dead player to lobby upon respawn ONLY for an actual death event.
                if record_respawn {
                    st.pending_respawn
                        .insert(victim, PendingRespawnTarget::Lobby);
                }

                let (winners, losers) = match winning_team {
                    Some(wt) => (m.team_members(wt), m.team_members(wt.opposite())),
                    None => (Vec::new(), Vec::new()),
                };
                let winner_hp_pots: Vec<(String, f32, usize)> = m
                    .participants
                    .iter()
                    .filter(|p| winning_team == Some(p.team) && p.alive)
                    .map(|p| (p.username.clone(), p.final_hp, p.final_pots))
                    .collect();
                let hits_summary: Vec<(String, u32)> = m
                    .participants
                    .iter()
                    .map(|p| (p.username.clone(), p.hits_landed))
                    .collect();
                let viewers = m.all_viewers();
                let mode = m.mode;
                let world_name = m.world_name.clone();
                let spectator_spawn = m.template.spectator_spawn.to_location();
                EliminationOutcome::MatchConcluded {
                    match_id: mid,
                    world_name,
                    spectator_spawn,
                    mode,
                    winning_team,
                    winners,
                    losers,
                    viewers,
                    winner_hp_pots,
                    hits_summary,
                }
            }
        };

        // Reset victim fire, XP & hunger drain outside lock.
        server.set_fire_ticks(victim, 0);
        server.set_experience(victim, 0.0, 0, 0);
        server.set_hunger_drain(victim, false);

        match outcome {
            EliminationOutcome::BecameSpectator {
                match_id,
                world_name,
                spectator_spawn,
                victim_name,
                killer_name,
                viewers,
            } => {
                if server.player_world(victim).as_deref() == Some(world_name.as_str()) {
                    server.set_health(victim, 20.0, 20);
                    server.clear_inventory(victim);
                    server.clear_potion_effects(victim);
                    let _ = server.set_gamemode(victim, GameMode::Spectator);
                    server.anticheat_exempt_ticks(victim, 20);
                    let _ = server.teleport_player(victim, spectator_spawn);
                }

                let elim_msg = match killer_name {
                    Some(k) => i18n::msg(
                        lang,
                        format!("§c{victim_name} §7被 §e{k} §7淘汰！"),
                        format!("§c{victim_name} §7was eliminated by §e{k}§7!"),
                    ),
                    None if cause == DamageCause::Void => i18n::msg(
                        lang,
                        format!("§c{victim_name} §7掉入虚空被淘汰！"),
                        format!("§c{victim_name} §7fell into the void!"),
                    ),
                    None => i18n::msg(
                        lang,
                        format!("§c{victim_name} §7已被淘汰！"),
                        format!("§c{victim_name} §7was eliminated!"),
                    ),
                };
                for v in viewers {
                    if server.player_world(v).as_deref() == Some(world_name.as_str()) {
                        let _ = server.send_message(v, elim_msg.clone());
                    }
                }
                self.refresh_match_scoreboards(server, match_id);
            }
            EliminationOutcome::MatchConcluded {
                match_id,
                world_name,
                spectator_spawn,
                mode,
                winning_team,
                winners,
                losers,
                viewers,
                winner_hp_pots,
                hits_summary,
            } => {
                // On void fall elimination that ends the match, lift victim to spectator_spawn
                // in Spectator mode so they do not keep falling in the void during the Ending period.
                if cause == DamageCause::Void
                    && server.player_world(victim).as_deref() == Some(world_name.as_str())
                {
                    let _ = server.set_gamemode(victim, GameMode::Spectator);
                    server.anticheat_movement_exempt_ticks(victim, 20);
                    let _ = server.teleport_player(victim, spectator_spawn);
                }

                // Reset XP, fire & hunger drain for participants still in this match world.
                for (u, _) in winners.iter().chain(losers.iter()) {
                    if server.player_world(*u).as_deref() == Some(world_name.as_str()) {
                        server.set_fire_ticks(*u, 0);
                        server.set_experience(*u, 0.0, 0, 0);
                        server.set_hunger_drain(*u, false);
                    }
                }

                let elo_deltas = if winning_team.is_some() {
                    self.storage.record_match(
                        mode,
                        &winners,
                        &losers,
                        cfg.elo_k_factor,
                        cfg.elo_initial,
                        cfg.elo_floor,
                    )
                } else {
                    Vec::new()
                };

                {
                    let mut st = self.state.lock();
                    if let Some(m) = st.matches.get_mut(&match_id) {
                        m.elo_deltas = elo_deltas;
                    }
                }

                let winner_names: Vec<String> = winners.iter().map(|(_, n)| n.clone()).collect();
                let winner_line = if winner_hp_pots.is_empty() {
                    if winner_names.is_empty() {
                        lang.tr("§e结果：平局", "§eResult: Draw").to_string()
                    } else if lang.is_en() {
                        format!("§aWinner: §f{}", winner_names.join(", "))
                    } else {
                        format!("§a胜者：§f{}", winner_names.join(", "))
                    }
                } else {
                    let parts: Vec<String> = winner_hp_pots
                        .iter()
                        .map(|(name, hp, pots)| {
                            if mode == DuelMode::NoDebuff {
                                if lang.is_en() {
                                    format!("§f{name} §c{hp:.1} HP §7({pots} pots)")
                                } else {
                                    format!("§f{name} §c{hp:.1} 血 §7(剩余 {pots} 瓶治疗)")
                                }
                            } else if lang.is_en() {
                                format!("§f{name} §c{hp:.1} HP")
                            } else {
                                format!("§f{name} §c{hp:.1} 血")
                            }
                        })
                        .collect();
                    if lang.is_en() {
                        format!("§aWinner: {}", parts.join("§7, "))
                    } else {
                        format!("§a胜者：{}", parts.join("§7, "))
                    }
                };

                let hits_parts: Vec<String> = hits_summary
                    .iter()
                    .map(|(n, h)| format!("§f{n}§7: §e{h}"))
                    .collect();
                let hits_line = if lang.is_en() {
                    format!("§7Hits landed: {}", hits_parts.join(" §8| "))
                } else {
                    format!("§7命中次数：{}", hits_parts.join(" §8| "))
                };

                let summary_msg = i18n::format_post_match_summary(
                    lang,
                    mode,
                    &winner_line,
                    &hits_line,
                );

                let winner_set: HashSet<Uuid> = winners.iter().map(|(u, _)| *u).collect();
                let loser_set: HashSet<Uuid> = losers.iter().map(|(u, _)| *u).collect();

                for viewer in viewers {
                    if server.player_world(viewer).as_deref() != Some(world_name.as_str()) {
                        continue;
                    }
                    let loc = server
                        .get_player(viewer)
                        .map(|p| p.location)
                        .unwrap_or_else(|| Location::new(0.5, 65.0, 0.5, 0.0, 0.0, true));
                    let (title, subtitle, sound) = if winning_team.is_none() {
                        (
                            lang.tr("§e§l平局", "§e§lDRAW"),
                            lang.tr("§7时间耗尽，本局平局", "§7Time expired — draw"),
                            "random.orb",
                        )
                    } else if winner_set.contains(&viewer) {
                        (
                            lang.tr("§a§l胜利！", "§a§lVICTORY"),
                            lang.tr("§7你赢得了本场决斗", "§7You won the duel!"),
                            "random.levelup",
                        )
                    } else if loser_set.contains(&viewer) {
                        (
                            lang.tr("§c§l失败", "§c§lDEFEAT"),
                            lang.tr("§7再接再厉", "§7Better luck next time!"),
                            "mob.villager.no",
                        )
                    } else {
                        (
                            lang.tr("§e§l对局结束", "§e§lMATCH OVER"),
                            lang.tr("§7正在返回大厅...", "§7Returning to lobby..."),
                            "random.orb",
                        )
                    };
                    let _ = server.send_title(
                        viewer,
                        Some(ChatComponent::from_legacy_str(title)),
                        Some(ChatComponent::from_legacy_str(subtitle)),
                        5,
                        50,
                        15,
                    );
                    server.play_sound(viewer, sound, loc, 1.0, 1.0);
                    let _ = server.send_message(viewer, summary_msg.clone());
                }

                self.refresh_match_scoreboards(server, match_id);
                self.refresh_npc_hologram(server);
            }
        }
    }

    fn finalize_match(&self, server: &dyn ServerHandle, match_id: MatchId) {
        let finalized = {
            let mut st = self.state.lock();
            let Some(mut m) = st.matches.remove(&match_id) else {
                return;
            };
            if st.world_match.get(&m.world_name) == Some(&match_id) {
                st.world_match.remove(&m.world_name);
            }

            let mut players_to_return = Vec::new();
            for p in &m.participants {
                if st.player_match.get(&p.uuid) == Some(&match_id) {
                    st.player_match.remove(&p.uuid);
                }
                st.pending_respawn.remove(&p.uuid);
                players_to_return.push(p.uuid);
            }
            for &spec in &m.spectators {
                if st.spectator_match.get(&spec) == Some(&match_id) {
                    st.spectator_match.remove(&spec);
                }
                st.pending_respawn.remove(&spec);
                players_to_return.push(spec);
            }

            let fire_positions = m.drain_all_fires();
            let active_pearls = std::mem::take(&mut m.active_pearls);
            // Keep `world_name` marked `in_use` in `st.pool` until rollback AND all player
            // evacuations complete outside the engine lock.
            (m.world_name, players_to_return, fire_positions, active_pearls)
        };

        let (world_name, players_to_return, fire_positions, mut active_pearls) = finalized;

        // Instant O(changes) rollback outside engine lock.
        if !fire_positions.is_empty() {
            let batch: Vec<(BlockPos, BlockState)> =
                fire_positions.into_iter().map(|pos| (pos, BlockState::AIR)).collect();
            server.set_blocks_batch(&world_name, &batch);
        }
        despawn_pearls(&world_name, &mut active_pearls, None, server);
        server.despawn_world_arrows(&world_name);
        server.despawn_dropped_items_in_world(&world_name);

        // Evacuate every player still inside `world_name` BEFORE releasing the arena back to the pool.
        for uuid in players_to_return {
            let in_other_duel = {
                let st = self.state.lock();
                st.player_match.contains_key(&uuid) || st.spectator_match.contains_key(&uuid)
            };
            if !in_other_duel && server.player_world(uuid).as_deref() == Some(world_name.as_str()) {
                self.return_player_to_lobby(server, uuid);
            }
        }

        // Release arena instance back to the pool ONLY AFTER all players have been evacuated.
        {
            let mut st = self.state.lock();
            let tick = st.tick;
            st.pool.release(&world_name, tick);
        }
        self.refresh_npc_hologram(server);
    }

    // ---- 20 Hz Tick Loop ----

    /// Advances all countdowns, active matches, Classic fire expiry, NoDebuff pearl physics &
    /// cooldowns, challenge expirations, scoreboards, and idle arena reaping by 1 tick.
    pub fn tick(&self, server: &dyn ServerHandle) {
        let cfg = self.config.read().clone();
        let lang = server.language();

        let mut expired_challenges = Vec::new();
        let mut countdown_notices: Vec<(String, Vec<Uuid>, u32, bool)> = Vec::new();
        let mut enable_hunger_drain: Vec<(String, Uuid)> = Vec::new();
        let mut pearl_impacts: Vec<PearlImpact> = Vec::new();
        let mut draw_matches: Vec<MatchId> = Vec::new();
        let mut matches_to_finalize: Vec<MatchId> = Vec::new();
        let mut scoreboards_to_refresh: Vec<MatchId> = Vec::new();
        let mut should_refresh_npc = false;

        {
            let mut st = self.state.lock();
            st.tick = st.tick.saturating_add(1);
            let tick = st.tick;

            // 1. Expire timed-out challenges.
            st.challenges.retain(|c| {
                if tick >= c.expires_at_tick {
                    expired_challenges.push((c.challenger, c.target_name.clone()));
                    false
                } else {
                    true
                }
            });

            // 2. Tick all matches.
            let max_pearl_cd = cfg.pearl_cooldown_ticks();
            let match_ids: Vec<MatchId> = st.matches.keys().copied().collect();
            for mid in match_ids {
                let Some(m) = st.matches.get_mut(&mid) else {
                    continue;
                };
                match m.phase {
                    MatchPhase::Countdown { ticks_remaining } => {
                        let next = ticks_remaining.saturating_sub(1);
                        if next == 0 {
                            m.phase = MatchPhase::Active {
                                elapsed_ticks: 0,
                                max_ticks: cfg.max_match_ticks(),
                            };
                            if m.mode == DuelMode::NoDebuff {
                                for p in &m.participants {
                                    if p.alive {
                                        enable_hunger_drain.push((m.world_name.clone(), p.uuid));
                                    }
                                }
                            }
                            countdown_notices.push((m.world_name.clone(), m.all_viewers(), 0, true));
                            scoreboards_to_refresh.push(mid);
                        } else {
                            m.phase = MatchPhase::Countdown {
                                ticks_remaining: next,
                            };
                            if next.is_multiple_of(20) {
                                countdown_notices.push((
                                    m.world_name.clone(),
                                    m.all_viewers(),
                                    next / 20,
                                    false,
                                ));
                                scoreboards_to_refresh.push(mid);
                            }
                        }
                    }
                    MatchPhase::Active {
                        elapsed_ticks,
                        max_ticks,
                    } => {
                        let next_elapsed = elapsed_ticks.saturating_add(1);
                        m.phase = MatchPhase::Active {
                            elapsed_ticks: next_elapsed,
                            max_ticks,
                        };

                        // Classic: auto-extinguish fire blocks after 8s (160t).
                        if m.mode == DuelMode::Classic && !m.placed_fires.is_empty() {
                            let expired = m.drain_expired_fires(tick);
                            if !expired.is_empty() {
                                let batch: Vec<(BlockPos, BlockState)> =
                                    expired.into_iter().map(|pos| (pos, BlockState::AIR)).collect();
                                server.set_blocks_batch(&m.world_name, &batch);
                            }
                        }

                        // NoDebuff: pearl cooldown XP bar + ActionBar + 20 Hz flight physics.
                        if m.mode == DuelMode::NoDebuff {
                            for p in &mut m.participants {
                                if !p.alive {
                                    continue;
                                }
                                if p.pearl_cooldown_ticks > 0 {
                                    p.pearl_cooldown_ticks -= 1;
                                    if p.pearl_cooldown_ticks == 0 {
                                        server.set_experience(p.uuid, 0.0, 0, 0);
                                        let _ = server
                                            .send_action_bar(p.uuid, i18n::pearl_ready_bar(lang));
                                    } else {
                                        let progress = (p.pearl_cooldown_ticks as f32
                                            / max_pearl_cd.max(1) as f32)
                                            .clamp(0.0, 1.0);
                                        let ceil_secs = p.pearl_cooldown_ticks.div_ceil(20) as i32;
                                        server.set_experience(p.uuid, progress, ceil_secs, 0);
                                        let _ = server.send_action_bar(
                                            p.uuid,
                                            i18n::pearl_cooldown_bar(lang, p.pearl_cooldown_ticks),
                                        );
                                    }
                                }
                            }

                            if !m.active_pearls.is_empty() {
                                let alive_locs: Vec<(Uuid, Location)> = m
                                    .participants
                                    .iter()
                                    .filter(|p| p.alive)
                                    .filter_map(|p| {
                                        server
                                            .get_player(p.uuid)
                                            .filter(|s| s.world == m.world_name)
                                            .map(|s| (p.uuid, s.location))
                                    })
                                    .collect();
                                let mut impacts = tick_match_pearls(
                                    &m.world_name,
                                    &m.template.bounds,
                                    &mut m.active_pearls,
                                    &alive_locs,
                                    server,
                                );
                                pearl_impacts.append(&mut impacts);
                            }
                        }

                        if next_elapsed >= max_ticks {
                            draw_matches.push(mid);
                        } else if next_elapsed.is_multiple_of(20) {
                            scoreboards_to_refresh.push(mid);
                        }
                    }
                    MatchPhase::Ending {
                        ticks_remaining,
                        winning_team,
                    } => {
                        let next = ticks_remaining.saturating_sub(1);
                        if next == 0 {
                            matches_to_finalize.push(mid);
                        } else {
                            m.phase = MatchPhase::Ending {
                                ticks_remaining: next,
                                winning_team,
                            };
                        }
                    }
                }
            }

            // 3. Reap idle surplus instances periodically (every 100 ticks = 5s).
            if tick.is_multiple_of(100) {
                let reaped = st.pool.reap_idle(
                    server,
                    cfg.warm_instances_per_map,
                    cfg.idle_reap_ticks(),
                    tick,
                );
                if !reaped.is_empty() {
                    tracing::debug!(?reaped, "reaped idle duels arena instances");
                }
            }
            if tick.is_multiple_of(20) {
                should_refresh_npc = true;
            }
        }

        // Execute deferred notifications & side effects OUTSIDE the engine lock.
        for (challenger, target_name) in expired_challenges {
            if server.get_player(challenger).is_some() {
                let _ = server.send_message(
                    challenger,
                    i18n::info_challenge_expired_sender(lang, &target_name),
                );
            }
        }

        for (world_name, uuid) in enable_hunger_drain {
            if server.player_world(uuid).as_deref() == Some(world_name.as_str()) {
                server.set_hunger_drain(uuid, true);
            }
        }

        for (world_name, viewers, secs, started) in countdown_notices {
            for v in viewers {
                if server.player_world(v).as_deref() != Some(world_name.as_str()) {
                    continue;
                }
                let loc = server
                    .get_player(v)
                    .map(|p| p.location)
                    .unwrap_or_else(|| Location::new(0.5, 65.0, 0.5, 0.0, 0.0, true));
                if started {
                    let _ = server.send_title(
                        v,
                        Some(ChatComponent::from_legacy_str(lang.tr("§a§l开始！", "§a§lFIGHT!"))),
                        None,
                        0,
                        20,
                        5,
                    );
                    server.play_sound(v, "note.pling", loc, 1.0, 2.0);
                } else {
                    let color = match secs {
                        1 => "§c§l",
                        2 | 3 => "§e§l",
                        _ => "§a§l",
                    };
                    let _ = server.send_title(
                        v,
                        Some(ChatComponent::from_legacy_str(&format!("{color}{secs}"))),
                        None,
                        0,
                        22,
                        4,
                    );
                    server.play_sound(v, "random.click", loc, 1.0, 1.0);
                }
            }
        }

        for impact in pearl_impacts {
            self.apply_pearl_impact(server, impact);
        }

        for mid in draw_matches {
            self.conclude_match_as_draw(server, mid);
        }

        for mid in scoreboards_to_refresh {
            self.refresh_match_scoreboards(server, mid);
        }

        for mid in matches_to_finalize {
            self.finalize_match(server, mid);
        }

        if should_refresh_npc {
            self.refresh_npc_hologram(server);
        }
    }

    fn apply_pearl_impact(&self, server: &dyn ServerHandle, impact: PearlImpact) {
        // Re-verify owner is still alive in an active match before teleporting/damaging.
        let still_alive = {
            let st = self.state.lock();
            st.player_match
                .get(&impact.owner)
                .and_then(|mid| st.matches.get(mid))
                .is_some_and(|m| {
                    m.phase.is_active()
                        && m.world_name == impact.world
                        && m.participant(impact.owner).is_some_and(|p| p.alive)
                })
        };
        if !still_alive {
            return;
        }

        server.anticheat_movement_exempt_ticks(impact.owner, 20);
        let _ = server.teleport_player(impact.owner, impact.landing);
        server.play_sound_world(&impact.world, "mob.endermen.portal", impact.landing, 1.0, 1.0);
        server.spawn_particle(
            &impact.world,
            PARTICLE_PORTAL,
            impact.landing,
            (0.3, 0.5, 0.3),
            0.1,
            20,
        );

        server.damage_player(impact.owner, impact.damage, None, DamageCause::Fall);

        // If lethal (e.g., on MockServerHandle where damage_player does not auto-fire PlayerDeathEvent),
        // trigger idempotent elimination cleanly without recording a pending respawn.
        if server
            .get_player(impact.owner)
            .is_some_and(|p| p.health <= 0.0)
        {
            self.eliminate_player(server, impact.owner, None, DamageCause::Fall, false);
        }
    }

    fn conclude_match_as_draw(&self, server: &dyn ServerHandle, match_id: MatchId) {
        let ending_ticks = self.config.read().ending_ticks();
        let lang = server.language();

        let info = {
            let mut st = self.state.lock();
            let Some(m) = st.matches.get_mut(&match_id) else {
                return;
            };
            if !m.phase.is_active() {
                return;
            }
            m.phase = MatchPhase::Ending {
                ticks_remaining: ending_ticks,
                winning_team: None,
            };
            despawn_pearls(&m.world_name, &mut m.active_pearls, None, server);
            for p in &mut m.participants {
                p.pearl_cooldown_ticks = 0;
            }
            (
                m.world_name.clone(),
                m.mode,
                m.all_viewers(),
                m.participants.iter().map(|p| p.uuid).collect::<Vec<_>>(),
            )
        };

        let (world_name, mode, viewers, participants) = info;
        for u in participants {
            if server.player_world(u).as_deref() == Some(world_name.as_str()) {
                server.set_fire_ticks(u, 0);
                server.set_experience(u, 0.0, 0, 0);
                server.set_hunger_drain(u, false);
            }
        }
        let summary = i18n::format_post_match_summary(
            lang,
            mode,
            lang.tr("§e结果：平局（超时）", "§eResult: Draw (Time Limit)"),
            lang.tr("§7时间耗尽，本局无胜负", "§7Time limit reached — draw"),
        );
        for v in viewers {
            if server.player_world(v).as_deref() != Some(world_name.as_str()) {
                continue;
            }
            let _ = server.send_title(
                v,
                Some(ChatComponent::from_legacy_str(lang.tr("§e§l平局", "§e§lDRAW"))),
                Some(ChatComponent::from_legacy_str(lang.tr(
                    "§7时间耗尽",
                    "§7Time limit reached",
                ))),
                5,
                50,
                15,
            );
            let _ = server.send_message(v, summary.clone());
        }
        self.refresh_match_scoreboards(server, match_id);
        self.refresh_npc_hologram(server);
    }

    // ---- Event Handlers ----

    pub fn on_block_place(&self, server: &dyn ServerHandle, ev: &mut BlockPlaceEvent) {
        if ev.cancelled {
            return;
        }
        let fire_duration = self.config.read().classic_fire_duration_ticks();
        let mut st = self.state.lock();
        let mid = st
            .player_match
            .get(&ev.uuid)
            .copied()
            .or_else(|| st.spectator_match.get(&ev.uuid).copied())
            .or_else(|| {
                server
                    .player_world(ev.uuid)
                    .and_then(|w| st.world_match.get(&w).copied())
            });
        let Some(mid) = mid else {
            return;
        };
        let tick = st.tick;
        let Some(m) = st.matches.get_mut(&mid) else {
            ev.cancelled = true;
            return;
        };
        if !m.phase.is_active() || m.spectators.contains(&ev.uuid) {
            ev.cancelled = true;
            return;
        }
        if m.mode == DuelMode::Classic
            && ev.new_state.block_id() == BLOCK_FIRE
            && m.template.bounds.contains_fire(ev.pos)
        {
            m.track_fire(ev.pos, tick + fire_duration);
        } else {
            ev.cancelled = true;
        }
    }

    pub fn on_block_break(&self, server: &dyn ServerHandle, ev: &mut BlockBreakEvent) {
        if ev.cancelled {
            return;
        }
        let mut st = self.state.lock();
        let mid = st
            .player_match
            .get(&ev.uuid)
            .copied()
            .or_else(|| st.spectator_match.get(&ev.uuid).copied())
            .or_else(|| {
                server
                    .player_world(ev.uuid)
                    .and_then(|w| st.world_match.get(&w).copied())
            });
        let Some(mid) = mid else {
            return;
        };
        let Some(m) = st.matches.get_mut(&mid) else {
            ev.cancelled = true;
            return;
        };
        if !m.phase.is_active() || m.spectators.contains(&ev.uuid) {
            ev.cancelled = true;
            return;
        }
        if m.mode == DuelMode::Classic {
            let is_fire = ev.previous_state.block_id() == BLOCK_FIRE
                || server.get_block_in(&m.world_name, ev.pos).block_id() == BLOCK_FIRE;
            if is_fire {
                m.remove_fire(ev.pos);
                return;
            }
        }
        ev.cancelled = true;
    }

    pub fn on_player_interact(&self, server: &dyn ServerHandle, ev: &mut PlayerInteractEvent) {
        if ev.cancelled || !ev.is_right_click {
            return;
        }
        let Some(player) = server.get_player(ev.uuid) else {
            return;
        };
        let held_slot = player.held_slot;
        let window_slot = HOTBAR_START + (held_slot as usize);
        let item = match ev.item.clone().or_else(|| server.get_player_slot(ev.uuid, window_slot)) {
            Some(it) if !it.is_empty() => it,
            _ => return,
        };

        let cfg = self.config.read().clone();
        let lang = server.language();

        let mut st = self.state.lock();
        if st.spectator_match.contains_key(&ev.uuid) {
            ev.cancelled = true;
            return;
        }
        let Some(&mid) = st.player_match.get(&ev.uuid) else {
            return;
        };
        let Some(m) = st.matches.get_mut(&mid) else {
            return;
        };
        let Some(p_idx) = m.participants.iter().position(|p| p.uuid == ev.uuid) else {
            return;
        };
        if !m.participants[p_idx].alive {
            ev.cancelled = true;
            return;
        }

        // During Countdown or Ending: block combat consumables/projectiles/flint & steel and resync slot.
        // Includes both drinkable (`373` non-splash) and splash (`373` splash) potions.
        if !m.phase.is_active() {
            let blocked_item = item.item_id == ITEM_ENDER_PEARL
                || item.item_id == ITEM_FLINT_AND_STEEL
                || item.item_id == ITEM_BOW
                || item.item_id == ITEM_FISHING_ROD
                || item.item_id == ITEM_POTION;
            if blocked_item {
                ev.cancelled = true;
                drop(st);
                let current = server.get_player_slot(ev.uuid, window_slot);
                server.set_player_slot(ev.uuid, window_slot, current);
            }
            return;
        }

        // Active NoDebuff Ender Pearl handling (`368`) with 16s cooldown + XP bar + flight.
        if m.mode == DuelMode::NoDebuff && item.item_id == ITEM_ENDER_PEARL {
            ev.cancelled = true;
            let remaining = m.participants[p_idx].pearl_cooldown_ticks;
            if remaining > 0 {
                drop(st);
                let _ = server.send_action_bar(ev.uuid, i18n::pearl_cooldown_bar(lang, remaining));
                let current = server.get_player_slot(ev.uuid, window_slot);
                server.set_player_slot(ev.uuid, window_slot, current);
                return;
            }

            // Atomically decrement held pearl stack by 1 before launching.
            if server
                .consume_one_from_slot_if(ev.uuid, window_slot, ITEM_ENDER_PEARL, None)
                .is_none()
            {
                return;
            }

            let cd_ticks = cfg.pearl_cooldown_ticks();
            m.participants[p_idx].pearl_cooldown_ticks = cd_ticks;
            let pearl = spawn_duel_pearl(
                &m.world_name,
                ev.uuid,
                player.location,
                player.entity_id,
                server,
            );
            m.active_pearls.push(pearl);
            drop(st);

            let ceil_secs = cd_ticks.div_ceil(20) as i32;
            server.set_experience(ev.uuid, 1.0, ceil_secs, 0);
            let _ = server.send_action_bar(ev.uuid, i18n::pearl_cooldown_bar(lang, cd_ticks));
        }
    }

    pub fn on_player_damage(&self, ev: &mut PlayerDamageEvent) {
        if ev.cancelled {
            return;
        }
        let st = self.state.lock();
        let victim_mid = st.player_match.get(&ev.uuid).copied();
        let victim_spec = st.spectator_match.contains_key(&ev.uuid);
        let attacker_mid = ev.attacker.and_then(|a| st.player_match.get(&a).copied());
        let attacker_spec = ev
            .attacker
            .is_some_and(|a| st.spectator_match.contains_key(&a));

        if victim_spec || attacker_spec {
            ev.cancelled = true;
            return;
        }

        let Some(mid) = victim_mid.or(attacker_mid) else {
            return;
        };
        let Some(m) = st.matches.get(&mid) else {
            return;
        };

        // Block all damage during Countdown and Ending.
        if !m.phase.is_active() {
            ev.cancelled = true;
            return;
        }

        // Cross-match or outsider interference check.
        if victim_mid != Some(mid) {
            ev.cancelled = true;
            return;
        }
        if let Some(att) = ev.attacker {
            if attacker_mid != Some(mid) {
                ev.cancelled = true;
                return;
            }
            if att != ev.uuid && m.team_of(att) == m.team_of(ev.uuid) {
                // 2v2 friendly fire protection!
                ev.cancelled = true;
                return;
            }
            if !m.participant(att).is_some_and(|p| p.alive) {
                ev.cancelled = true;
                return;
            }
        }
        if !m.participant(ev.uuid).is_some_and(|p| p.alive) {
            ev.cancelled = true;
        }
    }

    /// Records landed hits & last attacker credit at `EventPriority::Monitor` after cancellations.
    pub fn on_player_damage_monitor(&self, ev: &PlayerDamageEvent) {
        if ev.cancelled || !ev.damage.is_finite() {
            return;
        }
        // Record `last_attacker` on 0-damage projectiles (e.g. Classic fishing rod hits) for void credit.
        let is_zero_damage_projectile = ev.cause == DamageCause::Projectile && ev.damage == 0.0;
        if ev.damage <= 0.0 && !is_zero_damage_projectile {
            return;
        }
        let Some(attacker) = ev.attacker else {
            return;
        };
        if attacker == ev.uuid {
            return;
        }
        let mut st = self.state.lock();
        let Some(&mid) = st.player_match.get(&ev.uuid) else {
            return;
        };
        if st.player_match.get(&attacker) != Some(&mid) {
            return;
        }
        let tick = st.tick;
        let Some(m) = st.matches.get_mut(&mid) else {
            return;
        };
        if !m.phase.is_active() {
            return;
        }
        if let Some(victim) = m.participant_mut(ev.uuid) {
            victim.last_attacker = Some((attacker, tick));
        }
        if ev.damage > 0.0 && matches!(ev.cause, DamageCause::Melee | DamageCause::Projectile) {
            if let Some(att) = m.participant_mut(attacker) {
                att.hits_landed = att.hits_landed.saturating_add(1);
            }
        }
    }

    pub fn on_player_move(&self, server: &dyn ServerHandle, ev: &mut PlayerMoveEvent) {
        if ev.cancelled {
            return;
        }
        enum MoveAction {
            None,
            SnapToSpawn(Location),
            VoidEliminate,
        }

        let action = {
            let st = self.state.lock();
            let Some(&mid) = st.player_match.get(&ev.uuid) else {
                return;
            };
            let Some(m) = st.matches.get(&mid) else {
                return;
            };
            let Some(p) = m.participant(ev.uuid) else {
                return;
            };
            if !p.alive {
                return;
            }

            match m.phase {
                MatchPhase::Countdown { .. } => {
                    let dx = ev.to.x - p.spawn_loc.x;
                    let dz = ev.to.z - p.spawn_loc.z;
                    if dx * dx + dz * dz > 0.2 * 0.2 {
                        MoveAction::SnapToSpawn(Location::new(
                            p.spawn_loc.x,
                            p.spawn_loc.y,
                            p.spawn_loc.z,
                            ev.to.yaw,
                            ev.to.pitch,
                            true,
                        ))
                    } else {
                        MoveAction::None
                    }
                }
                MatchPhase::Active { .. } => {
                    if ev.to.y < m.template.void_y {
                        MoveAction::VoidEliminate
                    } else {
                        MoveAction::None
                    }
                }
                MatchPhase::Ending { .. } => MoveAction::None,
            }
        };

        match action {
            MoveAction::None => {}
            MoveAction::SnapToSpawn(target) => {
                ev.cancelled = true;
                server.anticheat_movement_exempt_ticks(ev.uuid, 10);
                let _ = server.teleport_player(ev.uuid, target);
            }
            MoveAction::VoidEliminate => {
                self.eliminate_player(server, ev.uuid, None, DamageCause::Void, false);
            }
        }
    }

    pub fn on_player_death(&self, server: &dyn ServerHandle, ev: &mut PlayerDeathEvent) {
        let in_duel = {
            let st = self.state.lock();
            st.player_match.contains_key(&ev.uuid)
                || server
                    .player_world(ev.uuid)
                    .is_some_and(|w| st.world_match.contains_key(&w))
        };
        if !in_duel {
            return;
        }
        ev.keep_inventory = true;
        ev.death_message = None;
        server.set_fire_ticks(ev.uuid, 0);
        self.eliminate_player(server, ev.uuid, ev.killer, ev.cause, true);
    }

    pub fn on_player_respawn(&self, server: &dyn ServerHandle, ev: &mut PlayerRespawnEvent) {
        let current_world = server.player_world(ev.uuid);
        let dest = {
            let mut st = self.state.lock();
            let in_duels_world = current_world
                .as_deref()
                .is_some_and(|w| st.pool.owns_world(w) || st.world_match.contains_key(w));
            if !in_duels_world {
                // Discard any stale pending_respawn entry and never hijack another plugin's respawn!
                st.pending_respawn.remove(&ev.uuid);
                None
            } else if let Some(target) = st.pending_respawn.remove(&ev.uuid) {
                Some(target)
            } else if let Some(&mid) = st.player_match.get(&ev.uuid) {
                match st.matches.get(&mid) {
                    Some(m) if m.phase.is_active() => Some(PendingRespawnTarget::MatchSpectator {
                        world: m.world_name.clone(),
                        location: m.template.spectator_spawn.to_location(),
                    }),
                    _ => Some(PendingRespawnTarget::Lobby),
                }
            } else {
                None
            }
        };

        match dest {
            Some(PendingRespawnTarget::MatchSpectator { world, location }) => {
                ev.respawn_world = world;
                ev.respawn_location = location;
                server.set_health(ev.uuid, 20.0, 20);
                server.set_fire_ticks(ev.uuid, 0);
                server.set_hunger_drain(ev.uuid, false);
                server.set_experience(ev.uuid, 0.0, 0, 0);
                server.clear_inventory(ev.uuid);
                server.clear_potion_effects(ev.uuid);
                let _ = server.set_gamemode(ev.uuid, GameMode::Spectator);
            }
            Some(PendingRespawnTarget::Lobby) => {
                let (lobby_world, lobby_spawn) = self.lobby_destination(server);
                ev.respawn_world = lobby_world;
                ev.respawn_location = lobby_spawn;
                self.last_scoreboard.remove(&ev.uuid);
                self.reset_player_for_lobby(server, ev.uuid);
            }
            None => {}
        }
    }

    pub fn on_player_drop_item(&self, server: &dyn ServerHandle, ev: &mut PlayerDropItemEvent) {
        if ev.cancelled {
            return;
        }
        let st = self.state.lock();
        if st.player_match.contains_key(&ev.uuid)
            || st.spectator_match.contains_key(&ev.uuid)
            || server
                .player_world(ev.uuid)
                .is_some_and(|w| st.pool.owns_world(&w))
        {
            ev.cancelled = true;
        }
    }

    pub fn on_player_shoot_bow(&self, ev: &mut PlayerShootBowEvent) {
        if ev.cancelled {
            return;
        }
        let st = self.state.lock();
        if st.spectator_match.contains_key(&ev.uuid) {
            ev.cancelled = true;
            return;
        }
        if let Some(&mid) = st.player_match.get(&ev.uuid) {
            if st.matches.get(&mid).is_some_and(|m| !m.phase.is_active()) {
                ev.cancelled = true;
            }
        }
    }

    pub fn on_player_item_consume(&self, ev: &mut PlayerItemConsumeEvent) {
        if ev.cancelled {
            return;
        }
        let st = self.state.lock();
        if st.spectator_match.contains_key(&ev.uuid) {
            ev.cancelled = true;
            return;
        }
        if let Some(&mid) = st.player_match.get(&ev.uuid) {
            if st.matches.get(&mid).is_some_and(|m| !m.phase.is_active()) {
                ev.cancelled = true;
            }
        }
    }

    pub fn on_player_quit(&self, server: &dyn ServerHandle, uuid: Uuid) {
        self.open_selectors.write().remove(&uuid);
        self.last_scoreboard.remove(&uuid);
        self.npc_click_cooldowns.lock().remove(&uuid);
        server.set_hunger_drain(uuid, false);

        let should_forfeit = {
            let mut st = self.state.lock();
            remove_from_queue_locked(&mut st, uuid);
            st.challenges
                .retain(|c| c.challenger != uuid && c.target != uuid);
            st.pending_respawn.remove(&uuid);

            if let Some(spec_mid) = st.spectator_match.remove(&uuid) {
                if let Some(m) = st.matches.get_mut(&spec_mid) {
                    m.spectators.remove(&uuid);
                }
            }

            if let Some(&mid) = st.player_match.get(&uuid) {
                match st.matches.get(&mid) {
                    Some(m) if m.phase.is_in_progress() => true,
                    Some(_) => {
                        st.player_match.remove(&uuid);
                        if let Some(m) = st.matches.get_mut(&mid) {
                            despawn_pearls(&m.world_name, &mut m.active_pearls, Some(uuid), server);
                        }
                        false
                    }
                    None => {
                        st.player_match.remove(&uuid);
                        false
                    }
                }
            } else {
                false
            }
        };

        if should_forfeit {
            self.eliminate_player(server, uuid, None, DamageCause::Custom, false);
            // Clean mapping after elimination so quit player won't be re-returned to lobby.
            let mut st = self.state.lock();
            st.player_match.remove(&uuid);
            st.pending_respawn.remove(&uuid);
        }
        self.refresh_npc_hologram(server);
    }

    pub fn on_player_world_change(
        &self,
        server: &dyn ServerHandle,
        uuid: Uuid,
        from_world: &str,
        to_world: &str,
    ) {
        if self.is_internal_transfer(uuid) || from_world == to_world {
            return;
        }
        let lobby_world = self.config.read().lobby_world.clone();

        enum WorldChangeAction {
            None,
            Forfeit,
            Ending,
            StopSpectate,
            LeftDuelsWorld,
        }

        let action = {
            let mut st = self.state.lock();
            // Always discard any stale pending_respawn whenever a player changes worlds.
            st.pending_respawn.remove(&uuid);

            // If queued and moved out of lobby into some other world, auto-dequeue cleanly.
            if from_world == lobby_world && to_world != lobby_world {
                remove_from_queue_locked(&mut st, uuid);
            }

            if let Some(&mid) = st.player_match.get(&uuid) {
                if let Some(m) = st.matches.get(&mid) {
                    if m.world_name == from_world && to_world != m.world_name {
                        if m.phase.is_in_progress() {
                            if m.participant(uuid).is_some_and(|p| p.alive) {
                                WorldChangeAction::Forfeit
                            } else {
                                // Already-eliminated 2v2 teammate exiting via external transfer (e.g. `/lobby`).
                                st.player_match.remove(&uuid);
                                WorldChangeAction::Ending
                            }
                        } else {
                            st.player_match.remove(&uuid);
                            WorldChangeAction::Ending
                        }
                    } else {
                        WorldChangeAction::None
                    }
                } else {
                    WorldChangeAction::None
                }
            } else if let Some(&spec_mid) = st.spectator_match.get(&uuid) {
                if st
                    .matches
                    .get(&spec_mid)
                    .is_some_and(|m| m.world_name == from_world && to_world != m.world_name)
                {
                    st.spectator_match.remove(&uuid);
                    if let Some(m) = st.matches.get_mut(&spec_mid) {
                        m.spectators.remove(&uuid);
                    }
                    WorldChangeAction::StopSpectate
                } else {
                    WorldChangeAction::None
                }
            } else if st.pool.owns_world(from_world) || st.world_match.contains_key(from_world) {
                WorldChangeAction::LeftDuelsWorld
            } else {
                WorldChangeAction::None
            }
        };

        match action {
            WorldChangeAction::None => {}
            WorldChangeAction::Forfeit => {
                self.clean_unmanaged_duel_exit(server, uuid);
                self.eliminate_player(server, uuid, None, DamageCause::Custom, false);
                let mut st = self.state.lock();
                st.player_match.remove(&uuid);
                st.pending_respawn.remove(&uuid);
            }
            WorldChangeAction::Ending
            | WorldChangeAction::StopSpectate
            | WorldChangeAction::LeftDuelsWorld => {
                self.clean_unmanaged_duel_exit(server, uuid);
            }
        }
        self.refresh_npc_hologram(server);
    }

    // ---- Sidebar Scoreboard ----

    pub fn refresh_match_scoreboards(&self, server: &dyn ServerHandle, match_id: MatchId) {
        let lang = server.language();
        let (footer, initial_elo) = {
            let cfg = self.config.read();
            (cfg.scoreboard_footer.clone(), cfg.elo_initial)
        };

        let snapshot = {
            let st = self.state.lock();
            let Some(m) = st.matches.get(&match_id) else {
                return;
            };
            let participants: Vec<(Uuid, String, DuelTeam, bool)> = m
                .participants
                .iter()
                .map(|p| (p.uuid, p.username.clone(), p.team, p.alive))
                .collect();
            let viewers = m.all_viewers();
            (
                m.world_name.clone(),
                m.mode,
                m.team_size,
                m.template.display_name.clone(),
                m.phase,
                participants,
                viewers,
            )
        };

        let (world_name, mode, size, map_name, phase, participants, viewers) = snapshot;
        let title = lang.tr("§6§l决斗竞技场", "§6§lDUELS");

        let time_line = match phase {
            MatchPhase::Countdown { ticks_remaining } => {
                let s = ticks_remaining.div_ceil(20);
                if lang.is_en() {
                    format!("§7Starting: §e{s}s")
                } else {
                    format!("§7倒计时：§e{s}秒")
                }
            }
            MatchPhase::Active { elapsed_ticks, .. } => {
                let mmss = i18n::format_duration_mmss(elapsed_ticks / 20);
                if lang.is_en() {
                    format!("§7Time: §f{mmss}")
                } else {
                    format!("§7用时：§f{mmss}")
                }
            }
            MatchPhase::Ending { .. } => lang.tr("§7状态：§a已结束", "§7Status: §aEnded").to_string(),
        };

        for viewer in viewers {
            if server.player_world(viewer).as_deref() != Some(world_name.as_str()) {
                continue;
            }
            let viewer_team = participants
                .iter()
                .find(|(u, _, _, _)| *u == viewer)
                .map(|(_, _, t, _)| *t);

            let opponent_line = match viewer_team {
                Some(my_team) => {
                    let opp_team = my_team.opposite();
                    let opp_names: Vec<&str> = participants
                        .iter()
                        .filter(|(_, _, t, _)| *t == opp_team)
                        .map(|(_, n, _, _)| n.as_str())
                        .collect();
                    let opp_alive = participants
                        .iter()
                        .filter(|(_, _, t, a)| *t == opp_team && *a)
                        .count();
                    if size == TeamSize::OneVOne {
                        let opp = opp_names.first().copied().unwrap_or("-");
                        if lang.is_en() {
                            format!("§7Opponent: §c{opp}")
                        } else {
                            format!("§7对手：§c{opp}")
                        }
                    } else if lang.is_en() {
                        format!("§7Enemies Alive: §c{opp_alive}/{}", opp_names.len())
                    } else {
                        format!("§7敌方存活：§c{opp_alive}/{}", opp_names.len())
                    }
                }
                None => {
                    let alive_a = participants
                        .iter()
                        .filter(|(_, _, t, a)| *t == DuelTeam::A && *a)
                        .count();
                    let alive_b = participants
                        .iter()
                        .filter(|(_, _, t, a)| *t == DuelTeam::B && *a)
                        .count();
                    if lang.is_en() {
                        format!("§aTeam A: {alive_a} §7vs §cTeam B: {alive_b}")
                    } else {
                        format!("§a红/A队: {alive_a} §7vs §c蓝/B队: {alive_b}")
                    }
                }
            };

            let stats = self.storage.get_or_default(viewer, "", initial_elo);
            let mode_stats = stats.for_mode(mode);

            let mode_line = if lang.is_en() {
                format!("§7Mode: §e{} {}", mode.short_name(), size.label())
            } else {
                format!("§7模式：§e{} {}", mode.short_name(), size.label())
            };
            let map_line = if lang.is_en() {
                format!("§7Map: §f{map_name}")
            } else {
                format!("§7地图：§f{map_name}")
            };
            let stats_line = if lang.is_en() {
                format!(
                    "§7Wins: §a{} §7(Streak §d{}§7)",
                    mode_stats.wins, mode_stats.streak
                )
            } else {
                format!(
                    "§7胜场：§a{} §7(连胜 §d{}§7)",
                    mode_stats.wins, mode_stats.streak
                )
            };

            let lines = vec![
                "§1".to_string(),
                mode_line,
                map_line,
                "§2".to_string(),
                opponent_line,
                time_line.clone(),
                "§3".to_string(),
                stats_line,
                "§4".to_string(),
                footer.clone(),
            ];

            if self
                .last_scoreboard
                .get(&viewer)
                .is_some_and(|prev| prev.0 == title && prev.1 == lines)
            {
                continue;
            }
            server.set_sidebar_scoreboard(viewer, title, &lines);
            self.last_scoreboard
                .insert(viewer, (title.to_string(), lines));
        }
    }

    /// Aborts all active matches cleanly on plugin shutdown, returning players to `lobby_world`,
    /// rolling back fire blocks, and unloading empty pooled worlds.
    pub fn shutdown_all(&self, server: &dyn ServerHandle) {
        self.despawn_lobby_npc(server);

        let open: Vec<Uuid> = self.open_selectors.write().drain().collect();
        for uuid in open {
            server.close_window(uuid, crate::DUELS_SELECTOR_WINDOW_ID);
        }

        let match_ids: Vec<MatchId> = self.state.lock().matches.keys().copied().collect();
        for mid in match_ids {
            self.finalize_match(server, mid);
        }

        let mut st = self.state.lock();
        st.queues.clear();
        st.player_queue.clear();
        st.challenges.clear();
        st.pending_respawn.clear();
        st.pool.unload_all_empty(server);
        drop(st);

        self.last_scoreboard.clear();
        self.npc_click_cooldowns.lock().clear();
    }
}

struct MatchLaunchPlan {
    match_id: MatchId,
    world_name: String,
    map_display_name: String,
    mode: DuelMode,
    team_size: TeamSize,
    transfers: Vec<(Uuid, Location)>,
}

fn remove_from_queue_locked(st: &mut DuelsEngineState, uuid: Uuid) -> Option<QueueKey> {
    let key = st.player_queue.remove(&uuid)?;
    if let Some(q) = st.queues.get_mut(&key) {
        q.retain(|(u, _)| *u != uuid);
    }
    Some(key)
}

fn create_match_locked(
    st: &mut DuelsEngineState,
    server: &dyn ServerHandle,
    cfg: &DuelsConfig,
    mode: DuelMode,
    team_size: TeamSize,
    team_a: Vec<(Uuid, String)>,
    team_b: Vec<(Uuid, String)>,
) -> anyhow::Result<MatchLaunchPlan> {
    let tick = st.tick;
    let (world_name, template): (String, ArenaTemplateConfig) =
        st.pool
            .acquire(server, &cfg.arenas, cfg.max_instances_per_map, tick)?;

    let match_id = st.next_match_id;
    st.next_match_id = st.next_match_id.saturating_add(1);

    let per_team = team_size.players_per_team();
    let mut participants = Vec::with_capacity(team_a.len() + team_b.len());
    let mut transfers = Vec::with_capacity(team_a.len() + team_b.len());

    for (idx, (uuid, username)) in team_a.into_iter().enumerate() {
        let spawn = template.team_spawn_location(true, idx, per_team);
        transfers.push((uuid, spawn));
        participants.push(MatchParticipant {
            uuid,
            username,
            team: DuelTeam::A,
            spawn_loc: spawn,
            alive: true,
            hits_landed: 0,
            last_attacker: None,
            pearl_cooldown_ticks: 0,
            final_hp: 20.0,
            final_pots: 0,
        });
        st.player_match.insert(uuid, match_id);
        st.pending_respawn.remove(&uuid);
    }
    for (idx, (uuid, username)) in team_b.into_iter().enumerate() {
        let spawn = template.team_spawn_location(false, idx, per_team);
        transfers.push((uuid, spawn));
        participants.push(MatchParticipant {
            uuid,
            username,
            team: DuelTeam::B,
            spawn_loc: spawn,
            alive: true,
            hits_landed: 0,
            last_attacker: None,
            pearl_cooldown_ticks: 0,
            final_hp: 20.0,
            final_pots: 0,
        });
        st.player_match.insert(uuid, match_id);
        st.pending_respawn.remove(&uuid);
    }

    let map_display_name = template.display_name.clone();
    st.world_match.insert(world_name.clone(), match_id);
    st.matches.insert(
        match_id,
        DuelMatch {
            id: match_id,
            world_name: world_name.clone(),
            template,
            mode,
            team_size,
            phase: MatchPhase::Countdown {
                ticks_remaining: cfg.countdown_ticks(),
            },
            participants,
            spectators: HashSet::new(),
            placed_fires: Vec::new(),
            active_pearls: Vec::new(),
            elo_deltas: Vec::new(),
        },
    );

    Ok(MatchLaunchPlan {
        match_id,
        world_name,
        map_display_name,
        mode,
        team_size,
        transfers,
    })
}
