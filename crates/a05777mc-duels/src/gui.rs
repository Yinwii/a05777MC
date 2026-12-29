//! Duels Mode Selector Chest GUI (`window_id = 60`, 27 slots).

use crate::i18n;
use crate::kit::{
    DuelMode, QueueKey, TeamSize, ITEM_BARRIER, ITEM_BOOK, ITEM_ENDER_PEARL, ITEM_FISHING_ROD,
    ITEM_IRON_SWORD, ITEM_POTION, POTION_SPLASH_HEALING_II,
};
use crate::runtime::DuelsRuntime;
use a05777mc_plugin::{InventoryClickEvent, ServerHandle, ServiceRegistry};
use a05777mc_types::{hide_flags, ChatComponent, ItemStack};
use uuid::Uuid;

/// Chest GUI window ID for the Duels mode selector.
pub const DUELS_SELECTOR_WINDOW_ID: u8 = 60;
/// Number of chest rows in the Duels selector GUI (`27` slots).
pub const DUELS_SELECTOR_ROWS: u8 = 3;

/// Selector GUI slot positions.
pub const SLOT_CLASSIC_1V1: usize = 10;
pub const SLOT_CLASSIC_2V2: usize = 12;
pub const SLOT_NODEBUFF_1V1: usize = 14;
pub const SLOT_NODEBUFF_2V2: usize = 16;
pub const SLOT_BOTTOM_CENTER: usize = 22;

/// Action bound to a clickable slot inside the Duels selector GUI.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SelectorAction {
    Queue(QueueKey),
    BottomCenter,
}

/// Maps a clicked GUI slot index to its [`SelectorAction`].
pub const fn selector_action_for_slot(slot: i16) -> Option<SelectorAction> {
    match slot {
        10 => Some(SelectorAction::Queue(QueueKey::new(
            DuelMode::Classic,
            TeamSize::OneVOne,
        ))),
        12 => Some(SelectorAction::Queue(QueueKey::new(
            DuelMode::Classic,
            TeamSize::TwoVTwo,
        ))),
        14 => Some(SelectorAction::Queue(QueueKey::new(
            DuelMode::NoDebuff,
            TeamSize::OneVOne,
        ))),
        16 => Some(SelectorAction::Queue(QueueKey::new(
            DuelMode::NoDebuff,
            TeamSize::TwoVTwo,
        ))),
        22 => Some(SelectorAction::BottomCenter),
        _ => None,
    }
}

impl DuelsRuntime {
    /// Opens the 27-slot Duels Mode Selector Chest GUI (`window_id = 60`) for `uuid`.
    pub fn open_selector_gui(&self, server: &dyn ServerHandle, uuid: Uuid) {
        let lang = server.language();
        let (c1_play, c1_q) = self.bucket_counts(QueueKey::new(DuelMode::Classic, TeamSize::OneVOne));
        let (c2_play, c2_q) = self.bucket_counts(QueueKey::new(DuelMode::Classic, TeamSize::TwoVTwo));
        let (n1_play, n1_q) =
            self.bucket_counts(QueueKey::new(DuelMode::NoDebuff, TeamSize::OneVOne));
        let (n2_play, n2_q) =
            self.bucket_counts(QueueKey::new(DuelMode::NoDebuff, TeamSize::TwoVTwo));

        let current_queue = self.player_queue(uuid);
        let initial_elo = self.config.read().elo_initial;
        let stats = self.storage.get_or_default(uuid, "", initial_elo);

        let items = if lang.is_en() {
            let bottom = if let Some(q) = current_queue {
                ItemStack::new(ITEM_BARRIER, 1, 0)
                    .with_display(
                        "§c§lLeave Queue",
                        [
                            format!("§7Queued for: §e{}", q.display_label(lang)),
                            String::new(),
                            "§eClick to leave.".to_string(),
                        ],
                    )
                    .with_hide_flags(hide_flags::ALL)
            } else {
                ItemStack::new(ITEM_BOOK, 1, 0)
                    .with_display(
                        "§e§lYour Duels Stats",
                        [
                            format!(
                                "§7Classic: §a{}W§7/§c{}L §7(Streak §d{}§7)",
                                stats.classic.wins, stats.classic.losses, stats.classic.streak
                            ),
                            format!(
                                "§7NoDebuff: §a{}W§7/§c{}L §7(Streak §d{}§7)",
                                stats.nodebuff.wins, stats.nodebuff.losses, stats.nodebuff.streak
                            ),
                            String::new(),
                            "§eClick to print detailed stats.".to_string(),
                        ],
                    )
                    .with_hide_flags(hide_flags::ALL)
            };
            vec![
                (
                    SLOT_CLASSIC_1V1,
                    ItemStack::new(ITEM_IRON_SWORD, 1, 0)
                        .with_display(
                            "§a§lClassic 1v1",
                            [
                                "§7Iron Armor • Sword • Rod • Bow • F&S".to_string(),
                                format!("§7Playing: §a{c1_play} §8| §7Queued: §e{c1_q}"),
                                String::new(),
                                "§eClick to join!".to_string(),
                            ],
                        )
                        .with_hide_flags(hide_flags::ALL),
                ),
                (
                    SLOT_CLASSIC_2V2,
                    ItemStack::new(ITEM_FISHING_ROD, 1, 0)
                        .with_display(
                            "§a§lClassic 2v2",
                            [
                                "§72v2 Team Classic PvP".to_string(),
                                format!("§7Playing: §a{c2_play} §8| §7Queued: §e{c2_q}"),
                                String::new(),
                                "§eClick to join!".to_string(),
                            ],
                        )
                        .with_hide_flags(hide_flags::ALL),
                ),
                (
                    SLOT_NODEBUFF_1V1,
                    ItemStack::new(ITEM_POTION, 1, POTION_SPLASH_HEALING_II)
                        .with_display(
                            "§d§lNoDebuff 1v1",
                            [
                                "§7Diamond Prot II • Pearls • 30 Splash Pots".to_string(),
                                format!("§7Playing: §a{n1_play} §8| §7Queued: §e{n1_q}"),
                                String::new(),
                                "§eClick to join!".to_string(),
                            ],
                        )
                        .with_hide_flags(hide_flags::ALL),
                ),
                (
                    SLOT_NODEBUFF_2V2,
                    ItemStack::new(ITEM_ENDER_PEARL, 1, 0)
                        .with_display(
                            "§d§lNoDebuff 2v2",
                            [
                                "§72v2 Team PotPvP with 16s Pearl Cooldown".to_string(),
                                format!("§7Playing: §a{n2_play} §8| §7Queued: §e{n2_q}"),
                                String::new(),
                                "§eClick to join!".to_string(),
                            ],
                        )
                        .with_hide_flags(hide_flags::ALL),
                ),
                (SLOT_BOTTOM_CENTER, bottom),
            ]
        } else {
            let bottom = if let Some(q) = current_queue {
                ItemStack::new(ITEM_BARRIER, 1, 0)
                    .with_display(
                        "§c§l退出排队",
                        [
                            format!("§7当前排队：§e{}", q.display_label(lang)),
                            String::new(),
                            "§e点击退出当前排队".to_string(),
                        ],
                    )
                    .with_hide_flags(hide_flags::ALL)
            } else {
                ItemStack::new(ITEM_BOOK, 1, 0)
                    .with_display(
                        "§e§l个人决斗战绩",
                        [
                            format!(
                                "§7经典 Classic：§a{}胜§7/§c{}负 §7(连胜 §d{}§7)",
                                stats.classic.wins, stats.classic.losses, stats.classic.streak
                            ),
                            format!(
                                "§7药水 NoDebuff：§a{}胜§7/§c{}负 §7(连胜 §d{}§7)",
                                stats.nodebuff.wins, stats.nodebuff.losses, stats.nodebuff.streak
                            ),
                            String::new(),
                            "§e点击在聊天栏查看详细战绩".to_string(),
                        ],
                    )
                    .with_hide_flags(hide_flags::ALL)
            };
            vec![
                (
                    SLOT_CLASSIC_1V1,
                    ItemStack::new(ITEM_IRON_SWORD, 1, 0)
                        .with_display(
                            "§a§l经典 Classic 1v1",
                            [
                                "§7铁套 • 铁剑 • 鱼竿 • 弓箭 • 打火石".to_string(),
                                format!("§7对战中：§a{c1_play} §8| §7排队中：§e{c1_q}"),
                                String::new(),
                                "§e点击加入排队".to_string(),
                            ],
                        )
                        .with_hide_flags(hide_flags::ALL),
                ),
                (
                    SLOT_CLASSIC_2V2,
                    ItemStack::new(ITEM_FISHING_ROD, 1, 0)
                        .with_display(
                            "§a§l经典 Classic 2v2",
                            [
                                "§7经典模式 2v2 双人组队对抗".to_string(),
                                format!("§7对战中：§a{c2_play} §8| §7排队中：§e{c2_q}"),
                                String::new(),
                                "§e点击加入排队".to_string(),
                            ],
                        )
                        .with_hide_flags(hide_flags::ALL),
                ),
                (
                    SLOT_NODEBUFF_1V1,
                    ItemStack::new(ITEM_POTION, 1, POTION_SPLASH_HEALING_II)
                        .with_display(
                            "§d§l药水 NoDebuff 1v1",
                            [
                                "§7保护II钻石套 • 末影珍珠 • 30瓶治疗药水".to_string(),
                                format!("§7对战中：§a{n1_play} §8| §7排队中：§e{n1_q}"),
                                String::new(),
                                "§e点击加入排队".to_string(),
                            ],
                        )
                        .with_hide_flags(hide_flags::ALL),
                ),
                (
                    SLOT_NODEBUFF_2V2,
                    ItemStack::new(ITEM_ENDER_PEARL, 1, 0)
                        .with_display(
                            "§d§l药水 NoDebuff 2v2",
                            [
                                "§7药水模式 2v2 组队对抗（珍珠冷却 16 秒）".to_string(),
                                format!("§7对战中：§a{n2_play} §8| §7排队中：§e{n2_q}"),
                                String::new(),
                                "§e点击加入排队".to_string(),
                            ],
                        )
                        .with_hide_flags(hide_flags::ALL),
                ),
                (SLOT_BOTTOM_CENTER, bottom),
            ]
        };

        let title = ChatComponent::from_legacy_str(lang.tr(
            "§8决斗竞技场 · 模式选择",
            "§8Duels • Mode Selector",
        ));
        if server.open_chest_gui(uuid, DUELS_SELECTOR_WINDOW_ID, title, DUELS_SELECTOR_ROWS, items) {
            self.open_selectors.write().insert(uuid);
        }
    }

    /// Handles clicks inside the Duels Mode Selector Chest GUI (`window_id == 60`).
    pub fn on_selector_click(
        &self,
        server: &dyn ServerHandle,
        services: &ServiceRegistry,
        ev: &mut InventoryClickEvent,
    ) {
        if ev.window_id != DUELS_SELECTOR_WINDOW_ID {
            return;
        }
        // Always cancel clicks in window 60 to prevent item theft.
        ev.cancelled = true;

        if Self::is_auth_locked(services, ev.uuid) {
            self.open_selectors.write().remove(&ev.uuid);
            server.close_window(ev.uuid, DUELS_SELECTOR_WINDOW_ID);
            let _ = server.send_message(ev.uuid, i18n::err_auth_locked(server.language()));
            return;
        }

        if !self.open_selectors.read().contains(&ev.uuid) {
            return;
        }
        if !matches!(ev.mode, 0 | 1) || !matches!(ev.button, 0 | 1) {
            return;
        }

        let Some(action) = selector_action_for_slot(ev.slot) else {
            return;
        };

        if !self.open_selectors.write().remove(&ev.uuid) {
            return;
        }
        server.close_window(ev.uuid, DUELS_SELECTOR_WINDOW_ID);

        match action {
            SelectorAction::Queue(key) => {
                self.enqueue_player(server, services, ev.uuid, key);
            }
            SelectorAction::BottomCenter => {
                if self.player_queue(ev.uuid).is_some() {
                    self.handle_leave(server, ev.uuid);
                } else {
                    self.send_stats_for_self(server, ev.uuid);
                }
            }
        }
    }

    /// Sends the player's own Duels stats to chat.
    pub fn send_stats_for_self(&self, server: &dyn ServerHandle, uuid: Uuid) {
        let lang = server.language();
        let initial_elo = self.config.read().elo_initial;
        let name = server
            .get_player(uuid)
            .map(|p| p.username)
            .unwrap_or_else(|| lang.tr("玩家", "Player").to_string());
        let stats = self.storage.get_or_default(uuid, &name, initial_elo);
        let _ = server.send_message(uuid, i18n::format_stats_message(lang, &stats));
    }
}
