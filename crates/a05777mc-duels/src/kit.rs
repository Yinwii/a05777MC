//! Authentic 1.8.9 Classic & NoDebuff PvP kits, mode enums, and inventory helpers.

use a05777mc_plugin::ServerHandle;
use a05777mc_types::{GameMode, ItemStack, ServerLanguage};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Standard MC 1.8.9 player window slot indices.
pub const SLOT_HELMET: usize = 5;
pub const SLOT_CHESTPLATE: usize = 6;
pub const SLOT_LEGGINGS: usize = 7;
pub const SLOT_BOOTS: usize = 8;
pub const MAIN_INV_START: usize = 9;
pub const MAIN_INV_END: usize = 36; // exclusive (9..=35 = 27 slots)
pub const HOTBAR_START: usize = 36;
pub const HOTBAR_END: usize = 45; // exclusive (36..=44 = 9 slots)

/// Block & Item IDs (MC 1.8.9).
pub const BLOCK_FIRE: u16 = 51;
pub const ITEM_FLINT_AND_STEEL: i16 = 259;
pub const ITEM_BOW: i16 = 261;
pub const ITEM_ARROW: i16 = 262;
pub const ITEM_IRON_SWORD: i16 = 267;
pub const ITEM_DIAMOND_SWORD: i16 = 276;
pub const ITEM_IRON_HELMET: i16 = 306;
pub const ITEM_IRON_CHESTPLATE: i16 = 307;
pub const ITEM_IRON_LEGGINGS: i16 = 308;
pub const ITEM_IRON_BOOTS: i16 = 309;
pub const ITEM_DIAMOND_HELMET: i16 = 310;
pub const ITEM_DIAMOND_CHESTPLATE: i16 = 311;
pub const ITEM_DIAMOND_LEGGINGS: i16 = 312;
pub const ITEM_DIAMOND_BOOTS: i16 = 313;
pub const ITEM_BOOK: i16 = 340;
pub const ITEM_FISHING_ROD: i16 = 346;
pub const ITEM_COOKED_BEEF: i16 = 364;
pub const ITEM_ENDER_PEARL: i16 = 368;
pub const ITEM_POTION: i16 = 373;
pub const ITEM_BARRIER: i16 = 166;

/// Classic Flint and Steel damage value leaving exactly 5 uses on a 64-durability tool.
pub const CLASSIC_FLINT_AND_STEEL_DAMAGE: i16 = 59;

/// MC 1.8.9 potion damage metadata values.
pub const POTION_SWIFTNESS_II: i16 = 8226;
pub const POTION_FIRE_RESISTANCE: i16 = 8259;
pub const POTION_SPLASH_HEALING_II: i16 = 16421;

/// MC 1.8.9 enchantment IDs.
pub const ENCH_PROTECTION: i16 = 0;
pub const ENCH_SHARPNESS: i16 = 16;
pub const ENCH_FIRE_ASPECT: i16 = 20;
pub const ENCH_UNBREAKING: i16 = 34;

/// Duels combat kit mode.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DuelMode {
    Classic,
    NoDebuff,
}

impl DuelMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "classic" | "cl" => Some(Self::Classic),
            "nodebuff" | "ndb" | "pot" | "potpvp" => Some(Self::NoDebuff),
            _ => None,
        }
    }

    pub const fn key(self) -> &'static str {
        match self {
            Self::Classic => "classic",
            Self::NoDebuff => "nodebuff",
        }
    }

    pub const fn display_name(self, lang: ServerLanguage) -> &'static str {
        match (self, lang) {
            (Self::Classic, ServerLanguage::Zh) => "经典 Classic",
            (Self::Classic, ServerLanguage::En) => "Classic",
            (Self::NoDebuff, ServerLanguage::Zh) => "药水 NoDebuff",
            (Self::NoDebuff, ServerLanguage::En) => "NoDebuff",
        }
    }

    pub const fn short_name(self) -> &'static str {
        match self {
            Self::Classic => "Classic",
            Self::NoDebuff => "NoDebuff",
        }
    }
}

/// Team size for a duel match.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub enum TeamSize {
    OneVOne,
    TwoVTwo,
}

impl TeamSize {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "1v1" | "1" | "solo" => Some(Self::OneVOne),
            "2v2" | "2" | "doubles" | "duo" => Some(Self::TwoVTwo),
            _ => None,
        }
    }

    pub const fn players_per_team(self) -> usize {
        match self {
            Self::OneVOne => 1,
            Self::TwoVTwo => 2,
        }
    }

    pub const fn total_players(self) -> usize {
        self.players_per_team() * 2
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::OneVOne => "1v1",
            Self::TwoVTwo => "2v2",
        }
    }
}

/// Queue bucket key combining [`DuelMode`] and [`TeamSize`].
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct QueueKey {
    pub mode: DuelMode,
    pub size: TeamSize,
}

impl QueueKey {
    pub const fn new(mode: DuelMode, size: TeamSize) -> Self {
        Self { mode, size }
    }

    pub fn display_label(self, lang: ServerLanguage) -> String {
        format!("{} {}", self.mode.display_name(lang), self.size.label())
    }
}

/// Side assignment within a duel match.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum DuelTeam {
    A,
    B,
}

impl DuelTeam {
    pub const fn opposite(self) -> Self {
        match self {
            Self::A => Self::B,
            Self::B => Self::A,
        }
    }
}

/// Builds the Classic Duels kit slot map `(player_window_slot, ItemStack)`.
///
/// - Armor (slots 5..=8): Iron Helmet, Chestplate, Leggings, Boots — Unbreaking III (`34:3`)
/// - Hotbar:
///   - Slot 0 (`36`): Iron Sword (`267`, Unbreaking III)
///   - Slot 1 (`37`): Fishing Rod (`346`, Unbreaking III)
///   - Slot 2 (`38`): Bow (`261`, Unbreaking III)
///   - Slot 3 (`39`): Flint and Steel (`259`, damage `59` = 5 uses remaining, unenchanted)
///   - Slot 8 (`44`): Arrows (`262`, count `5`)
pub fn build_classic_kit() -> Vec<(usize, ItemStack)> {
    let unb3 = &[(ENCH_UNBREAKING, 3)];
    vec![
        (SLOT_HELMET, ItemStack::new(ITEM_IRON_HELMET, 1, 0).with_enchants(unb3)),
        (SLOT_CHESTPLATE, ItemStack::new(ITEM_IRON_CHESTPLATE, 1, 0).with_enchants(unb3)),
        (SLOT_LEGGINGS, ItemStack::new(ITEM_IRON_LEGGINGS, 1, 0).with_enchants(unb3)),
        (SLOT_BOOTS, ItemStack::new(ITEM_IRON_BOOTS, 1, 0).with_enchants(unb3)),
        (HOTBAR_START, ItemStack::new(ITEM_IRON_SWORD, 1, 0).with_enchants(unb3)),
        (HOTBAR_START + 1, ItemStack::new(ITEM_FISHING_ROD, 1, 0).with_enchants(unb3)),
        (HOTBAR_START + 2, ItemStack::new(ITEM_BOW, 1, 0).with_enchants(unb3)),
        (
            HOTBAR_START + 3,
            ItemStack::new(ITEM_FLINT_AND_STEEL, 1, CLASSIC_FLINT_AND_STEEL_DAMAGE),
        ),
        (HOTBAR_START + 8, ItemStack::new(ITEM_ARROW, 5, 0)),
    ]
}

/// Builds the NoDebuff Duels kit slot map `(player_window_slot, ItemStack)`.
///
/// - Armor (slots 5..=8): Diamond set — Protection II (`0:2`) + Unbreaking III (`34:3`)
/// - Hotbar:
///   - Slot 0 (`36`): Diamond Sword (`276`, Sharpness II `16:2`, Fire Aspect II `20:2`, Unbreaking III `34:3`)
///   - Slot 1 (`37`): Ender Pearls (`368`, count `16`)
///   - Slot 2 (`38`): Drinkable Swiftness II (`373`, damage `8226`)
///   - Slot 3 (`39`): Drinkable Fire Resistance (`373`, damage `8259`)
///   - Slots 4..=7 (`40..=43`): Splash Instant Health II (`373`, damage `16421`) × 4
///   - Slot 8 (`44`): Cooked Beef / Steak (`364`, count `64`)
/// - Main Inventory (27 slots, `9..=35`):
///   - Slot `9`: Drinkable Swiftness II (`373`, damage `8226`) × 1 (total 2 Speed II)
///   - Slots `10..=35`: Splash Instant Health II (`373`, damage `16421`) × 26 (total 30 Splash Healing II)
pub fn build_nodebuff_kit() -> Vec<(usize, ItemStack)> {
    let armor_ench = &[(ENCH_PROTECTION, 2), (ENCH_UNBREAKING, 3)];
    let sword_ench = &[
        (ENCH_SHARPNESS, 2),
        (ENCH_FIRE_ASPECT, 2),
        (ENCH_UNBREAKING, 3),
    ];

    let mut items = Vec::with_capacity(4 + 9 + 27);
    items.push((
        SLOT_HELMET,
        ItemStack::new(ITEM_DIAMOND_HELMET, 1, 0).with_enchants(armor_ench),
    ));
    items.push((
        SLOT_CHESTPLATE,
        ItemStack::new(ITEM_DIAMOND_CHESTPLATE, 1, 0).with_enchants(armor_ench),
    ));
    items.push((
        SLOT_LEGGINGS,
        ItemStack::new(ITEM_DIAMOND_LEGGINGS, 1, 0).with_enchants(armor_ench),
    ));
    items.push((
        SLOT_BOOTS,
        ItemStack::new(ITEM_DIAMOND_BOOTS, 1, 0).with_enchants(armor_ench),
    ));

    // Hotbar
    items.push((
        HOTBAR_START,
        ItemStack::new(ITEM_DIAMOND_SWORD, 1, 0).with_enchants(sword_ench),
    ));
    items.push((HOTBAR_START + 1, ItemStack::new(ITEM_ENDER_PEARL, 16, 0)));
    items.push((
        HOTBAR_START + 2,
        ItemStack::new(ITEM_POTION, 1, POTION_SWIFTNESS_II),
    ));
    items.push((
        HOTBAR_START + 3,
        ItemStack::new(ITEM_POTION, 1, POTION_FIRE_RESISTANCE),
    ));
    for offset in 4..=7 {
        items.push((
            HOTBAR_START + offset,
            ItemStack::new(ITEM_POTION, 1, POTION_SPLASH_HEALING_II),
        ));
    }
    items.push((HOTBAR_START + 8, ItemStack::new(ITEM_COOKED_BEEF, 64, 0)));

    // Main inventory (slot 9 = second Speed II, slots 10..=35 = 26 Splash Healing II)
    items.push((
        MAIN_INV_START,
        ItemStack::new(ITEM_POTION, 1, POTION_SWIFTNESS_II),
    ));
    for slot in (MAIN_INV_START + 1)..MAIN_INV_END {
        items.push((
            slot,
            ItemStack::new(ITEM_POTION, 1, POTION_SPLASH_HEALING_II),
        ));
    }

    items
}

/// Resets player combat vitals and applies the requested [`DuelMode`] kit.
pub fn prepare_player_for_duel(server: &dyn ServerHandle, uuid: Uuid, mode: DuelMode) {
    let _ = server.set_gamemode(uuid, GameMode::Survival);
    server.set_health(uuid, 20.0, 20);
    server.set_food_saturation(uuid, 5.0);
    server.set_hunger_drain(uuid, false);
    server.set_fire_ticks(uuid, 0);
    server.clear_potion_effects(uuid);
    server.set_experience(uuid, 0.0, 0, 0);
    server.clear_inventory(uuid);

    let kit = match mode {
        DuelMode::Classic => build_classic_kit(),
        DuelMode::NoDebuff => build_nodebuff_kit(),
    };
    for (slot, item) in kit {
        server.set_player_slot(uuid, slot, Some(item));
    }
    server.set_held_slot(uuid, 0);
}

/// Counts remaining Splash Instant Health II potions (`373:16421`) in the player's inventory.
pub fn count_remaining_splash_heals(server: &dyn ServerHandle, uuid: Uuid) -> usize {
    server
        .get_player_inventory(uuid)
        .into_iter()
        .skip(MAIN_INV_START)
        .take(HOTBAR_END - MAIN_INV_START)
        .flatten()
        .filter(|item| {
            !item.is_empty()
                && item.item_id == ITEM_POTION
                && item.damage == POTION_SPLASH_HEALING_II
        })
        .map(|item| usize::try_from(item.count).unwrap_or(0))
        .sum()
}

/// Returns `true` if `item` is a splash potion (`item_id == 373` and splash bit `0x4000` set).
pub const fn is_splash_potion(item: &ItemStack) -> bool {
    item.item_id == ITEM_POTION && (item.damage & 0x4000) != 0
}
