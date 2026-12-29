//! Procedural 1.8.9 PvP Duels Arena generator for a05777MC.
//!
//! Generates 3 visually distinct, symmetric, compact `48×48` PvP arenas (each fitting cleanly
//! inside `4×4 = 16` chunks = ~0.5 MB RAM) with 100% flat solid full-cube PvP floors, clear
//! vertical combat volume, recessed lighting, and unbroken perimeter + `BARRIER` ceiling
//! containment so Ender Pearls and players can never escape:
//!
//! - `colosseum` — Roman Colosseum / 斗兽场
//! - `courtyard` — Medieval Stone Courtyard / 石砌庭院
//! - `temple` — Desert Sandstone Temple / 沙漠神殿

use crate::anvil::{AnvilError, AnvilStorage};
use crate::block;
use crate::generator::EmptyGenerator;
use crate::original_maps::primitives::{
    biome, coord_hash, is_full_standable_solid, LocalAxis, LocalDir, LocalFrame, MapCanvas,
};
use crate::world::World;
use a05777mc_types::{BlockPos, BlockState, Difficulty, Dimension, Direction};
use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::sync::Arc;

/// Standardized PvP floor Y level across all Duels arenas (players stand at `y = 65.0`).
pub const DUELS_FLOOR_Y: i32 = 64;
/// Solid flat PvP floor half-extent (`x, z ∈ [-22..=22]`).
pub const DUELS_FLOOR_HALF_EXTENT: i32 = 22;
/// Standardized playable interior half-extent (`x, z ∈ [-21..=21]`).
pub const DUELS_PLAYABLE_HALF_EXTENT: i32 = 21;
/// Standardized playable interior max Y (`y ∈ [64..=76]`).
pub const DUELS_PLAYABLE_MAX_Y: i32 = 76;
/// Inner perimeter containment wall coordinate (`max(|x|, |z|) == 23`).
pub const DUELS_WALL_INNER: i32 = 23;
/// Outer architectural footprint limit (`max(|x|, |z|) <= 26`, strictly inside `4×4 = 16` chunks).
pub const DUELS_OUTER_EXTENT: i32 = 26;
/// Watertight `BARRIER` ceiling Y coordinate across `[-23..=23, -23..=23]`.
pub const DUELS_BARRIER_CEILING_Y: i32 = 79;
/// Standardized playable interior minimum bounds `(-21, 64, -21)`.
pub const DUELS_BOUNDS_MIN: (i32, i32, i32) = (
    -DUELS_PLAYABLE_HALF_EXTENT,
    DUELS_FLOOR_Y,
    -DUELS_PLAYABLE_HALF_EXTENT,
);
/// Standardized playable interior maximum bounds `(21, 76, 21)`.
pub const DUELS_BOUNDS_MAX: (i32, i32, i32) = (
    DUELS_PLAYABLE_HALF_EXTENT,
    DUELS_PLAYABLE_MAX_Y,
    DUELS_PLAYABLE_HALF_EXTENT,
);
/// Standardized Spawn A `(x, y, z, yaw, pitch)` — facing South (`+Z`) directly at Spawn B.
pub const DUELS_SPAWN_A: (f64, f64, f64, f32, f32) = (0.5, 65.0, -16.5, 0.0, 0.0);
/// Standardized Spawn B `(x, y, z, yaw, pitch)` — facing North (`-Z`) directly at Spawn A (34 blocks apart).
pub const DUELS_SPAWN_B: (f64, f64, f64, f32, f32) = (0.5, 65.0, 17.5, 180.0, 0.0);
/// Standardized centered overhead spectator vantage `(x, y, z, yaw, pitch)` inside the arena.
pub const DUELS_SPECTATOR_SPAWN: (f64, f64, f64, f32, f32) = (0.5, 72.0, 0.5, 0.0, 45.0);
/// Standardized void elimination threshold.
pub const DUELS_VOID_Y: f64 = 50.0;
/// Exact expected chunk count (`4×4` chunks covering `cx, cz ∈ [-2..=1]`).
pub const DUELS_EXPECTED_CHUNKS: usize = 16;

/// Metadata specification for a procedural Duels arena world.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct DuelsMapSpec {
    pub slug: &'static str,
    pub zh_name: &'static str,
    pub en_name: &'static str,
    pub theme_summary: &'static str,
}

/// All 3 canonical procedural Duels arenas generated under `maps/duels/<slug>`.
pub const ALL_DUELS_MAPS: &[DuelsMapSpec] = &[
    DuelsMapSpec {
        slug: "colosseum",
        zh_name: "斗兽场",
        en_name: "Roman Colosseum",
        theme_summary: "Two-tier arched Sandstone & Stone Brick Roman amphitheater with recessed Glowstone lighting, imperial red/blue corner arches, and flush travertine & stone-brick combat ring",
    },
    DuelsMapSpec {
        slug: "courtyard",
        zh_name: "石砌庭院",
        en_name: "Medieval Stone Courtyard",
        theme_summary: "Medieval Stone Brick & Oak Log crenellated courtyard ramparts with 4 corner watchtower pillars, glowing Sea Lantern sconces, outer oak-leaf trellises, and weathered stone-brick crossways",
    },
    DuelsMapSpec {
        slug: "temple",
        zh_name: "沙漠神殿",
        en_name: "Desert Sandstone Temple",
        theme_summary: "Desert Sandstone & Terracotta sanctum with flush inlaid orange/blue geometric hardened-clay carpet, stepped pyramid parapets, and 4 gold-capped corner obelisk pillars",
    },
];

/// Complete in-memory geometry and standardized coordinates for a built Duels arena.
#[derive(Clone, Debug)]
pub struct BuiltDuelsArena {
    pub spec: DuelsMapSpec,
    pub canvas: MapCanvas,
    pub bounds_min: BlockPos,
    pub bounds_max: BlockPos,
    pub spawn_a: (f64, f64, f64, f32, f32),
    pub spawn_b: (f64, f64, f64, f32, f32),
    pub spectator_spawn: (f64, f64, f64, f32, f32),
    pub void_y: f64,
}

/// Quantitative summary returned after building, validating, and persisting a Duels arena.
#[derive(Clone, Debug)]
pub struct BuiltDuelsReport {
    pub slug: &'static str,
    pub chunk_count: usize,
    pub unique_block_ids: usize,
    pub total_blocks: usize,
    pub tile_entities: usize,
    pub min_floor_light: u8,
}

/// Returns the canonical slugs of all 3 Duels arena maps.
pub fn duels_map_slugs() -> Vec<&'static str> {
    ALL_DUELS_MAPS.iter().map(|s| s.slug).collect()
}

/// Constructs a single Duels arena in memory by slug and validates all PvP geometry,
/// containment, symmetry, chunk-footprint, and lighting invariants before returning.
pub fn build_duels_arena_data(slug: &str) -> Result<BuiltDuelsArena, AnvilError> {
    let built = match slug {
        "colosseum" => build_colosseum(),
        "courtyard" => build_courtyard(),
        "temple" => build_temple(),
        other => {
            return Err(AnvilError::CorruptRegion(format!(
                "unknown Duels arena slug: {other}"
            )));
        }
    };
    let _ = validate_duels_arena(&built)?;
    Ok(built)
}

/// Builds, validates, and saves a single Duels arena `.mca` world into `out_dir`.
pub fn build_duels_map(
    slug: &str,
    out_dir: impl AsRef<Path>,
) -> Result<BuiltDuelsReport, AnvilError> {
    let built = build_duels_arena_data(slug)?;
    let min_floor_light = validate_duels_arena(&built)?;
    save_duels_arena(&built, out_dir, min_floor_light)
}

/// Builds, validates, and saves all 3 Duels arenas into `duels_root/<slug>` (e.g. `maps/duels/<slug>`).
pub fn build_all_duels_maps(
    duels_root: impl AsRef<Path>,
) -> Result<Vec<BuiltDuelsReport>, AnvilError> {
    let root = duels_root.as_ref();
    fs::create_dir_all(root)?;
    let mut reports = Vec::with_capacity(ALL_DUELS_MAPS.len());
    for spec in ALL_DUELS_MAPS {
        let report = build_duels_map(spec.slug, root.join(spec.slug))?;
        reports.push(report);
    }
    Ok(reports)
}

fn save_duels_arena(
    built: &BuiltDuelsArena,
    out_dir: impl AsRef<Path>,
    min_floor_light: u8,
) -> Result<BuiltDuelsReport, AnvilError> {
    let out_dir = out_dir.as_ref();
    clear_region_dir(out_dir)?;
    let storage = AnvilStorage::new(out_dir);
    let world = World::new(
        format!("duels_{}", built.spec.slug),
        Arc::new(EmptyGenerator::new()),
        Some(storage),
        Difficulty::Normal,
        Dimension::Overworld,
    );
    built.canvas.flush_to_world(&world);
    let chunk_count = world.save_all_dirty()?;
    Ok(BuiltDuelsReport {
        slug: built.spec.slug,
        chunk_count,
        unique_block_ids: built.canvas.unique_block_ids().len(),
        total_blocks: built.canvas.blocks.len(),
        tile_entities: built.canvas.block_entities.len(),
        min_floor_light,
    })
}

/// Returns `true` if `block_id` is an opaque full-cube solid block safe for flat PvP floors
/// (excludes air, barriers, slabs, stairs, fences, walls, carpets, glass, liquids, and fire).
#[inline]
pub const fn is_pvp_floor_cube(block_id: u16) -> bool {
    is_full_standable_solid(block_id)
        && !block::is_transparent(block_id)
        && block_id != block::BARRIER
}

/// Validates every gameplay, containment, chunk-budget, and lighting invariant on a built Duels arena.
/// Returns the minimum effective light level (`max(sky, block)`) across all playable floor tiles.
pub fn validate_duels_arena(built: &BuiltDuelsArena) -> Result<u8, AnvilError> {
    let slug = built.spec.slug;
    let fail = |msg: String| AnvilError::CorruptRegion(format!("[duels/{slug}] {msg}"));

    // 1. Verify compact 4x4 = 16 chunk footprint (`x, z ∈ [-32..=31]`).
    let (min_x, max_x, min_z, max_z) = built.canvas.xz_bounds();
    if min_x < -32 || max_x > 31 || min_z < -32 || max_z > 31 {
        return Err(fail(format!(
            "arena footprint ({min_x}..={max_x}, {min_z}..={max_z}) exceeds 4x4 chunk box [-32..=31]"
        )));
    }
    let chunk_set: HashSet<(i32, i32)> = built
        .canvas
        .blocks
        .keys()
        .map(|p| (p.x.div_euclid(16), p.z.div_euclid(16)))
        .collect();
    if chunk_set.len() != DUELS_EXPECTED_CHUNKS {
        return Err(fail(format!(
            "expected exactly {DUELS_EXPECTED_CHUNKS} chunks (4x4), got {}",
            chunk_set.len()
        )));
    }

    // 2. Verify 100% solid full-cube PvP floor at y = 64 across [-22..=22, -22..=22]
    //    and solid sub-floor foundation at y = 62..=63.
    for x in -DUELS_FLOOR_HALF_EXTENT..=DUELS_FLOOR_HALF_EXTENT {
        for z in -DUELS_FLOOR_HALF_EXTENT..=DUELS_FLOOR_HALF_EXTENT {
            let floor_st = built.canvas.get(x, DUELS_FLOOR_Y, z);
            if !is_pvp_floor_cube(floor_st.block_id()) {
                return Err(fail(format!(
                    "non-solid or non-full-cube floor block {floor_st:?} at ({x}, {DUELS_FLOOR_Y}, {z})"
                )));
            }
            for sub_y in [DUELS_FLOOR_Y - 2, DUELS_FLOOR_Y - 1] {
                let sub = built.canvas.get(x, sub_y, z);
                if !is_pvp_floor_cube(sub.block_id()) {
                    return Err(fail(format!(
                        "missing solid sub-floor block {sub:?} at ({x}, {sub_y}, {z})"
                    )));
                }
            }
        }
    }

    // 3. Verify 100% clear AIR across [-22..=22, -22..=22] for y = 65..=78 (superset of [-21..=21], y = 65..=76).
    for x in -DUELS_FLOOR_HALF_EXTENT..=DUELS_FLOOR_HALF_EXTENT {
        for z in -DUELS_FLOOR_HALF_EXTENT..=DUELS_FLOOR_HALF_EXTENT {
            for y in (DUELS_FLOOR_Y + 1)..DUELS_BARRIER_CEILING_Y {
                let st = built.canvas.get(x, y, z);
                if !st.is_air() {
                    return Err(fail(format!(
                        "obstructed interior volume at ({x}, {y}, {z}): {st:?}"
                    )));
                }
            }
        }
    }

    // 4. Verify unbroken watertight perimeter wall shell at max(|x|, |z|) == 23 for y = 65..=78.
    for x in -DUELS_WALL_INNER..=DUELS_WALL_INNER {
        for z in -DUELS_WALL_INNER..=DUELS_WALL_INNER {
            if x.abs().max(z.abs()) != DUELS_WALL_INNER {
                continue;
            }
            for y in (DUELS_FLOOR_Y + 1)..DUELS_BARRIER_CEILING_Y {
                let st = built.canvas.get(x, y, z);
                if !is_full_standable_solid(st.block_id()) {
                    return Err(fail(format!(
                        "perimeter containment gap at ({x}, {y}, {z}): {st:?}"
                    )));
                }
            }
        }
    }

    // 5. Verify unbroken BARRIER ceiling at y = 79 across [-23..=23, -23..=23].
    for x in -DUELS_WALL_INNER..=DUELS_WALL_INNER {
        for z in -DUELS_WALL_INNER..=DUELS_WALL_INNER {
            let st = built.canvas.get(x, DUELS_BARRIER_CEILING_Y, z);
            if st.block_id() != block::BARRIER {
                return Err(fail(format!(
                    "ceiling barrier gap at ({x}, {DUELS_BARRIER_CEILING_Y}, {z}): {st:?}"
                )));
            }
        }
    }

    // 6. Verify standardized spawns & spectator clearance.
    for (label, &(sx, sy, sz, _, _)) in [
        ("spawn_a", &built.spawn_a),
        ("spawn_b", &built.spawn_b),
        ("spectator_spawn", &built.spectator_spawn),
    ] {
        let bx = sx.floor() as i32;
        let by = sy.floor() as i32;
        let bz = sz.floor() as i32;
        if bx.abs() > DUELS_PLAYABLE_HALF_EXTENT || bz.abs() > DUELS_PLAYABLE_HALF_EXTENT {
            return Err(fail(format!("{label} ({sx},{sy},{sz}) outside playable XZ")));
        }
        if !built.canvas.get(bx, by, bz).is_air() || !built.canvas.get(bx, by + 1, bz).is_air() {
            return Err(fail(format!("{label} ({sx},{sy},{sz}) obstructed")));
        }
        if label != "spectator_spawn"
            && !is_pvp_floor_cube(built.canvas.get(bx, by - 1, bz).block_id())
        {
            return Err(fail(format!("{label} ({sx},{sy},{sz}) lacks solid floor")));
        }
    }

    // 7. Verify flushed real-chunk lighting across all playable floor tiles (y = 65).
    let world = World::new(
        format!("verify_duels_{slug}"),
        Arc::new(EmptyGenerator::new()),
        None,
        Difficulty::Normal,
        Dimension::Overworld,
    );
    built.canvas.flush_to_world(&world);
    let mut min_light = 15u8;
    for x in -DUELS_PLAYABLE_HALF_EXTENT..=DUELS_PLAYABLE_HALF_EXTENT {
        for z in -DUELS_PLAYABLE_HALF_EXTENT..=DUELS_PLAYABLE_HALF_EXTENT {
            let pos = BlockPos::new(x, DUELS_FLOOR_Y + 1, z);
            let light = sample_effective_light(&world, pos);
            if light < min_light {
                min_light = light;
            }
        }
    }
    if min_light < 12 {
        return Err(fail(format!(
            "playable floor lighting too dim: min_light={min_light} (<12)"
        )));
    }

    Ok(min_light)
}

fn sample_effective_light(world: &World, pos: BlockPos) -> u8 {
    let (sky, blk) = world.get_light_levels(pos);
    sky.max(blk)
}

/// Returns the 4 outward-facing cardinal [`LocalFrame`]s anchored at `(0, 64, 0)`:
/// `[North (-Z / Spawn A), South (+Z / Spawn B), East (+X), West (-X)]`.
fn four_wall_frames() -> [LocalFrame; 4] {
    [
        LocalFrame::new(0, DUELS_FLOOR_Y, 0, Direction::North),
        LocalFrame::new(0, DUELS_FLOOR_Y, 0, Direction::South),
        LocalFrame::new(0, DUELS_FLOOR_Y, 0, Direction::East),
        LocalFrame::new(0, DUELS_FLOOR_Y, 0, Direction::West),
    ]
}

/// Stamps the solid 2-layer base foundation (`y = 62` Bedrock + `y = 63` sub-base) across
/// `[-extent..=extent, -extent..=extent]` so nothing can ever clip beneath the arena floor.
fn fill_base_foundation(canvas: &mut MapCanvas, extent: i32, sub_layer: BlockState) {
    let bedrock = BlockState::new(block::BEDROCK, 0);
    canvas.fill(
        -extent,
        DUELS_FLOOR_Y - 2,
        -extent,
        extent,
        DUELS_FLOOR_Y - 2,
        extent,
        bedrock,
    );
    canvas.fill(
        -extent,
        DUELS_FLOOR_Y - 1,
        -extent,
        extent,
        DUELS_FLOOR_Y - 1,
        extent,
        sub_layer,
    );
}

/// Finalizes containment invariants on every Duels arena:
/// 1. Clears all playable interior air `[-22..=22, -22..=22], y ∈ [65..=78]`
/// 2. Seals every open/non-full-solid cell on `max(|x|, |z|) == 23, y ∈ [65..=78]` with `BARRIER`
/// 3. Places an unbroken `BARRIER` ceiling across `[-23..=23, -23..=23]` at `y = 79`
fn seal_arena_enclosure(canvas: &mut MapCanvas) {
    let barrier = BlockState::new(block::BARRIER, 0);

    // 1. Guarantee 100% unobstructed interior air up to ceiling.
    canvas.clear_box(
        -DUELS_FLOOR_HALF_EXTENT,
        DUELS_FLOOR_Y + 1,
        -DUELS_FLOOR_HALF_EXTENT,
        DUELS_FLOOR_HALF_EXTENT,
        DUELS_BARRIER_CEILING_Y - 1,
        DUELS_FLOOR_HALF_EXTENT,
    );

    // 2. Seal any recessed arch openings & upper sky wall at max(|x|, |z|) == 23 with BARRIER.
    for x in -DUELS_WALL_INNER..=DUELS_WALL_INNER {
        for z in -DUELS_WALL_INNER..=DUELS_WALL_INNER {
            if x.abs().max(z.abs()) != DUELS_WALL_INNER {
                continue;
            }
            for y in (DUELS_FLOOR_Y + 1)..DUELS_BARRIER_CEILING_Y {
                let st = canvas.get(x, y, z);
                if !is_full_standable_solid(st.block_id()) {
                    canvas.set(x, y, z, barrier);
                }
            }
        }
    }

    // 3. Unbroken BARRIER ceiling across [-23..=23, -23..=23] at y = 79.
    canvas.fill(
        -DUELS_WALL_INNER,
        DUELS_BARRIER_CEILING_Y,
        -DUELS_WALL_INNER,
        DUELS_WALL_INNER,
        DUELS_BARRIER_CEILING_Y,
        DUELS_WALL_INNER,
        barrier,
    );
}

fn wrap_built_arena(spec: DuelsMapSpec, mut canvas: MapCanvas) -> BuiltDuelsArena {
    seal_arena_enclosure(&mut canvas);
    BuiltDuelsArena {
        spec,
        canvas,
        bounds_min: BlockPos::new(DUELS_BOUNDS_MIN.0, DUELS_BOUNDS_MIN.1, DUELS_BOUNDS_MIN.2),
        bounds_max: BlockPos::new(DUELS_BOUNDS_MAX.0, DUELS_BOUNDS_MAX.1, DUELS_BOUNDS_MAX.2),
        spawn_a: DUELS_SPAWN_A,
        spawn_b: DUELS_SPAWN_B,
        spectator_spawn: DUELS_SPECTATOR_SPAWN,
        void_y: DUELS_VOID_Y,
    }
}

// ================================================================================================
// 1. COLOSSEUM — Roman Colosseum / 斗兽场
// ================================================================================================

fn build_colosseum() -> BuiltDuelsArena {
    let mut canvas = MapCanvas::new(biome::PLAINS);

    let sand_raw = BlockState::new(block::SANDSTONE, 0);
    let sand_chiseled = BlockState::new(block::SANDSTONE, 1);
    let sand_smooth = BlockState::new(block::SANDSTONE, 2);
    let red_sand_smooth = BlockState::new(block::RED_SANDSTONE, 2);
    let stone_brick = BlockState::new(block::STONE_BRICK, 0);
    let stone_brick_chiseled = BlockState::new(block::STONE_BRICK, 3);
    let glowstone = BlockState::new(block::GLOWSTONE, 0);
    let gold = BlockState::new(block::GOLD_BLOCK, 0);
    let quartz = BlockState::new(block::QUARTZ_BLOCK, 0);
    let red_clay = BlockState::new(block::STAINED_HARDENED_CLAY, 14);
    let blue_clay = BlockState::new(block::STAINED_HARDENED_CLAY, 11);
    let red_wool = BlockState::new(block::WOOL, 14);
    let blue_wool = BlockState::new(block::WOOL, 11);
    let sand_slab_top = BlockState::new(block::STONE_SLAB, 9);
    let sand_slab_bot = BlockState::new(block::STONE_SLAB, 1);

    // 1. Solid foundation (y = 62 bedrock, y = 63 stone) across full 53x53 footprint.
    fill_base_foundation(&mut canvas, DUELS_OUTER_EXTENT, BlockState::new(block::STONE, 0));

    // 2. Flat 100% solid full-cube Roman arena floor at y = 64.
    for x in -DUELS_OUTER_EXTENT..=DUELS_OUTER_EXTENT {
        for z in -DUELS_OUTER_EXTENT..=DUELS_OUTER_EXTENT {
            let ax = x.abs();
            let az = z.abs();
            let cheb = ax.max(az);
            let r = f64::from(x).hypot(f64::from(z));

            let mat = if cheb >= 23 {
                sand_smooth
            } else if cheb == 22 {
                stone_brick
            } else if cheb == 21 {
                if (ax + az) % 2 == 0 {
                    sand_chiseled
                } else {
                    sand_smooth
                }
            } else if ax == 0 && az == 0 {
                gold
            } else if ax <= 1 && az <= 1 {
                stone_brick_chiseled
            } else if (5.2..=6.2).contains(&r) {
                if ax <= 1 || az <= 1 {
                    sand_chiseled
                } else {
                    stone_brick
                }
            } else if r < 5.2 {
                if ax == 0 || az == 0 || ax == az {
                    sand_chiseled
                } else {
                    sand_smooth
                }
            } else if (14.5..=15.6).contains(&r) {
                if ax <= 1 || az <= 1 {
                    sand_chiseled
                } else {
                    stone_brick
                }
            } else if (ax <= 1 && (6..=20).contains(&az)) || (az <= 1 && (6..=20).contains(&ax)) {
                if (ax + az) % 3 == 0 {
                    sand_chiseled
                } else {
                    sand_smooth
                }
            } else {
                // Subtle symmetric Roman sand travertine grain.
                let h = coord_hash(ax, DUELS_FLOOR_Y, az, 101) % 10;
                if h < 2 {
                    sand_raw
                } else {
                    sand_smooth
                }
            };
            canvas.set(x, DUELS_FLOOR_Y, z, mat);
        }
    }

    // Flush inlaid spawn rings at Spawn A (0, 64, -17) and Spawn B (0, 64, 17).
    for &(sz, team_clay) in &[(-17i32, red_clay), (17i32, blue_clay)] {
        for dx in -1i32..=1 {
            for dz in -1i32..=1 {
                let mat = if dx == 0 && dz == 0 {
                    sand_smooth
                } else if dx.abs() == 1 && dz.abs() == 1 {
                    sand_chiseled
                } else {
                    team_clay
                };
                canvas.set(dx, DUELS_FLOOR_Y, sz + dz, mat);
            }
        }
    }

    // 3. Two-tier arched Roman Colosseum perimeter walls (y = 65..=74) on all 4 sides.
    let frames = four_wall_frames();
    let pier_positions = [-21i32, -15, -9, -3, 3, 9, 15, 21];
    let bay_centers = [-18i32, -12, -6, 0, 6, 12, 18];

    for (side_idx, frame) in frames.iter().enumerate() {
        let side_banner_wool: u8 = match side_idx {
            0 => 14, // North (Spawn A) -> Imperial Red
            1 => 11, // South (Spawn B) -> Imperial Blue
            2 => 14, // East -> Red accent
            _ => 11, // West -> Blue accent
        };
        let side_stripe = if side_banner_wool == 14 {
            red_clay
        } else {
            blue_clay
        };

        // Continuous lower Roman podium (dy = 1..=2 => y = 65..=66) and mid entablature (dy = 7 => y = 71).
        for along in -22i32..=22 {
            // Podium at depth = 23..=25
            frame.set(&mut canvas, 23, 1, along, stone_brick);
            frame.set(
                &mut canvas,
                23,
                2,
                along,
                if pier_positions.contains(&along) {
                    sand_chiseled
                } else {
                    sand_smooth
                },
            );
            frame.set(&mut canvas, 24, 1, along, sand_raw);
            frame.set(&mut canvas, 24, 2, along, side_stripe);
            frame.set(&mut canvas, 25, 1, along, stone_brick);
            frame.set(&mut canvas, 25, 2, along, sand_raw);

            // Solid mid entablature frieze (y = 71)
            frame.set(
                &mut canvas,
                23,
                7,
                along,
                if along.rem_euclid(2) == 0 {
                    stone_brick
                } else {
                    sand_chiseled
                },
            );
            frame.set(&mut canvas, 24, 7, along, sand_smooth);
            frame.set(&mut canvas, 25, 7, along, stone_brick);
            frame.set(&mut canvas, 26, 7, along, sand_slab_top);

            // Attic crown trim on outer ring (y = 75, depth = 25)
            frame.set(
                &mut canvas,
                25,
                11,
                along,
                if along.rem_euclid(2) == 0 {
                    sand_slab_bot
                } else {
                    sand_smooth
                },
            );
        }

        // Structural Roman piers rising full height y = 65..=74 with exterior pilasters at depth = 26.
        for &p in &pier_positions {
            for dy in 3i32..=6 {
                frame.set(
                    &mut canvas,
                    23,
                    dy,
                    p,
                    if dy == 6 { sand_chiseled } else { sand_smooth },
                );
                frame.set(&mut canvas, 24, dy, p, sand_raw);
                frame.set(&mut canvas, 25, dy, p, stone_brick);
            }
            for dy in 8i32..=10 {
                frame.set(
                    &mut canvas,
                    23,
                    dy,
                    p,
                    if dy == 10 { sand_chiseled } else { stone_brick },
                );
                frame.set(&mut canvas, 24, dy, p, sand_smooth);
                frame.set(&mut canvas, 25, dy, p, sand_smooth);
            }
            // Exterior pilaster buttress at depth = 26 (y = 65..=74)
            for dy in 1i32..=10 {
                frame.set(
                    &mut canvas,
                    26,
                    dy,
                    p,
                    if dy == 1 || dy == 7 || dy == 10 {
                        stone_brick
                    } else {
                        sand_smooth
                    },
                );
            }
        }

        // 7 arched two-tier bays per wall.
        for (bay_i, &c) in bay_centers.iter().enumerate() {
            let bay_wool: u8 = if side_idx < 2 {
                side_banner_wool
            } else if bay_i % 2 == 0 {
                14
            } else {
                11
            };
            let bay_clay = if bay_wool == 14 { red_clay } else { blue_clay };

            // Solid rear colosseum masonry at depth = 25 across dy = 3..=6 and dy = 8..=10
            for off in -2i32..=2 {
                for dy in 3i32..=6 {
                    let mat = if off == 0 && dy == 4 {
                        glowstone
                    } else if off == 0 && dy == 5 {
                        bay_clay
                    } else if dy == 3 {
                        stone_brick
                    } else {
                        sand_raw
                    };
                    frame.set(&mut canvas, 25, dy, c + off, mat);
                }
                for dy in 8i32..=10 {
                    let mat = if off == 0 && dy == 9 {
                        glowstone
                    } else if dy == 10 {
                        stone_brick
                    } else {
                        sand_smooth
                    };
                    frame.set(&mut canvas, 25, dy, c + off, mat);
                }
            }

            // Tier 1 Roman Arch at depth = 24 (dy = 3..=6 => y = 67..=70)
            frame.set(&mut canvas, 24, 3, c - 2, sand_smooth);
            frame.set(&mut canvas, 24, 4, c - 2, sand_smooth);
            frame.set_stair(
                &mut canvas,
                24,
                5,
                c - 2,
                block::SANDSTONE_STAIRS,
                LocalDir::Left,
                true,
            );
            frame.set(&mut canvas, 24, 6, c - 2, sand_smooth);
            frame.set_stair(
                &mut canvas,
                24,
                6,
                c - 1,
                block::SANDSTONE_STAIRS,
                LocalDir::Left,
                true,
            );

            frame.set(&mut canvas, 24, 6, c, stone_brick_chiseled);

            frame.set_stair(
                &mut canvas,
                24,
                6,
                c + 1,
                block::SANDSTONE_STAIRS,
                LocalDir::Right,
                true,
            );
            frame.set(&mut canvas, 24, 6, c + 2, sand_smooth);
            frame.set_stair(
                &mut canvas,
                24,
                5,
                c + 2,
                block::SANDSTONE_STAIRS,
                LocalDir::Right,
                true,
            );
            frame.set(&mut canvas, 24, 4, c + 2, sand_smooth);
            frame.set(&mut canvas, 24, 3, c + 2, sand_smooth);

            // Subtle imperial accent trim at center bay (c == 0)
            if c == 0 {
                frame.set(&mut canvas, 25, 3, c, red_sand_smooth);
                frame.set(&mut canvas, 25, 6, c, quartz);
            }

            // Tier 2 Upper Colonnade Arch at depth = 24 (dy = 8..=10 => y = 72..=74)
            frame.set(&mut canvas, 24, 8, c - 2, stone_brick);
            frame.set_stair(
                &mut canvas,
                24,
                9,
                c - 2,
                block::STONE_BRICK_STAIRS,
                LocalDir::Left,
                true,
            );
            frame.set(&mut canvas, 24, 10, c - 2, sand_smooth);
            frame.set(&mut canvas, 24, 10, c - 1, sand_smooth);
            frame.set(&mut canvas, 24, 10, c, sand_chiseled);
            frame.set(&mut canvas, 24, 10, c + 1, sand_smooth);
            frame.set(&mut canvas, 24, 10, c + 2, sand_smooth);
            frame.set_stair(
                &mut canvas,
                24,
                9,
                c + 2,
                block::STONE_BRICK_STAIRS,
                LocalDir::Right,
                true,
            );
            frame.set(&mut canvas, 24, 8, c + 2, stone_brick);

            // Hanging imperial banners on alternating upper gallery bays (facing inward).
            if bay_i % 2 == 1 {
                frame.place_banner(
                    &mut canvas,
                    24,
                    8,
                    c,
                    LocalDir::Back,
                    bay_wool,
                    &[("bo", 4), ("cs", 4)],
                );
            }
        }
    }

    // 4. Decorative Red/Blue Imperial Corner Arches at all 4 corners (|x|, |z| ∈ [23..=26]).
    for &(sx, sz) in &[(-1i32, -1i32), (1, -1), (-1, 1), (1, 1)] {
        let is_red = sz < 0; // North corners = Red (Spawn A side), South corners = Blue (Spawn B side)
        let team_clay = if is_red { red_clay } else { blue_clay };
        let team_wool = if is_red { red_wool } else { blue_wool };
        let banner_meta: u8 = if is_red { 14 } else { 11 };

        // Solid inner corner pier at (23*sx, 65..=74, 23*sz)
        for y in 65i32..=74 {
            let mat = match y {
                65 | 71 => stone_brick,
                66 | 72 => team_clay,
                70 | 74 => sand_chiseled,
                _ => sand_smooth,
            };
            canvas.set(sx * 23, y, sz * 23, mat);
        }

        // Corner pavilion arch structure across [23..=26] x [23..=26]
        for dx in 23i32..=26 {
            for dz in 23i32..=26 {
                if dx == 23 && dz == 23 {
                    continue;
                }
                let wx = sx * dx;
                let wz = sz * dz;
                let is_outer_corner = dx == 26 && dz == 26;
                let is_outer_edge = dx == 26 || dz == 26;
                let is_mid_arch = (dx == 24 && dz == 25) || (dx == 25 && dz == 24);

                for y in 65i32..=75 {
                    let mat = if is_outer_corner {
                        if y == 65 || y == 71 || y == 75 {
                            stone_brick
                        } else {
                            sand_smooth
                        }
                    } else if is_outer_edge {
                        match y {
                            65 | 71 => stone_brick,
                            68 | 73 if dx == 25 || dz == 25 => glowstone,
                            69 | 74 => team_clay,
                            75 => sand_chiseled,
                            _ => sand_raw,
                        }
                    } else if dx == 25 && dz == 25 {
                        // Inner pavilion vault core with glowing brazier column
                        match y {
                            65 | 66 | 71 => stone_brick,
                            68 | 73 => glowstone,
                            72 | 74 => team_wool,
                            75 => gold,
                            _ => sand_smooth,
                        }
                    } else if is_mid_arch {
                        // Decorative red/blue corner arch band
                        match y {
                            65 | 66 => stone_brick,
                            70 | 74 => team_clay,
                            71 => sand_chiseled,
                            75 => sand_smooth,
                            _ => BlockState::AIR,
                        }
                    } else {
                        // (24, 24) inner corner recess framing the diagonal arch
                        match y {
                            65 | 66 => stone_brick,
                            71 => team_clay,
                            74 => sand_chiseled,
                            75 => sand_slab_bot,
                            _ => BlockState::AIR,
                        }
                    };
                    if !mat.is_air() {
                        canvas.set(wx, y, wz, mat);
                    }
                }
            }
        }

        // Crowning corner brazier & banner at (25*sx, 76, 25*sz)
        canvas.set(sx * 25, 76, sz * 25, glowstone);
        canvas.set(sx * 26, 76, sz * 26, sand_slab_bot);
        let rot: u8 = match (sx, sz) {
            (-1, -1) => 14, // SE
            (1, -1) => 2,   // SW
            (-1, 1) => 10,  // NE
            _ => 6,         // NW
        };
        canvas.place_standing_banner(
            BlockPos::new(sx * 24, 72, sz * 24),
            rot,
            banner_meta,
            &[("bo", 4), ("flo", 4)],
        );
    }

    wrap_built_arena(ALL_DUELS_MAPS[0], canvas)
}

// ================================================================================================
// 2. COURTYARD — Medieval Stone Courtyard / 石砌庭院
// ================================================================================================

fn build_courtyard() -> BuiltDuelsArena {
    let mut canvas = MapCanvas::new(biome::FOREST);

    let stone_brick = BlockState::new(block::STONE_BRICK, 0);
    let mossy_brick = BlockState::new(block::STONE_BRICK, 1);
    let cracked_brick = BlockState::new(block::STONE_BRICK, 2);
    let chiseled_brick = BlockState::new(block::STONE_BRICK, 3);
    let andesite = BlockState::new(block::STONE, 5);
    let polished_andesite = BlockState::new(block::STONE, 6);
    let cobble = BlockState::new(block::COBBLESTONE, 0);
    let mossy_cobble = BlockState::new(block::MOSSY_COBBLESTONE, 0);
    let oak_log_y = BlockState::new(block::LOG, 0);
    let spruce_planks = BlockState::new(block::PLANKS, 1);
    let oak_leaves = BlockState::new(block::LEAVES, 4); // bit 4 = no decay
    let spruce_leaves = BlockState::new(block::LEAVES, 5); // bit 4 = no decay
    let oak_fence = BlockState::new(block::FENCE, 0);
    let iron_bars = BlockState::new(block::IRON_BARS, 0);
    let cobble_wall = BlockState::new(block::COBBLESTONE_WALL, 0);
    let sea_lantern = BlockState::new(block::SEA_LANTERN, 0);
    let glowstone = BlockState::new(block::GLOWSTONE, 0);
    let stone_brick_slab_bot = BlockState::new(block::STONE_SLAB, 5);
    let stone_brick_slab_top = BlockState::new(block::STONE_SLAB, 13);

    // 1. Solid foundation (y = 62 bedrock, y = 63 stone).
    fill_base_foundation(&mut canvas, DUELS_OUTER_EXTENT, BlockState::new(block::STONE, 0));

    // 2. Flat 100% solid full-cube Medieval Stone Courtyard floor at y = 64.
    for x in -DUELS_OUTER_EXTENT..=DUELS_OUTER_EXTENT {
        for z in -DUELS_OUTER_EXTENT..=DUELS_OUTER_EXTENT {
            let ax = x.abs();
            let az = z.abs();
            let cheb = ax.max(az);
            let manhattan = ax + az;

            let mat = if cheb >= 23 {
                stone_brick
            } else if cheb == 22 {
                if (ax + az) % 2 == 0 {
                    polished_andesite
                } else {
                    cobble
                }
            } else if ax == 0 && az == 0 {
                sea_lantern
            } else if manhattan == 1 {
                chiseled_brick
            } else if manhattan <= 5 {
                if manhattan == 5 || ax == az {
                    polished_andesite
                } else if manhattan == 3 {
                    chiseled_brick
                } else {
                    stone_brick
                }
            } else if ax == 2 || az == 2 {
                // Crisp Polished Andesite walkway curbing along both cardinal avenues
                if cheb <= 21 {
                    polished_andesite
                } else {
                    stone_brick
                }
            } else if ax <= 1 || az <= 1 {
                // Cardinal cobblestone & stone-brick courtyard path
                if (ax == 0 && az % 4 == 0) || (az == 0 && ax % 4 == 0) {
                    chiseled_brick
                } else {
                    let h = coord_hash(ax, DUELS_FLOOR_Y, az, 211) % 8;
                    match h {
                        0..=2 => cobble,
                        3..=5 => stone_brick,
                        _ => cracked_brick,
                    }
                }
            } else if cheb >= 19 {
                // Weathered moss-kissed courtyard margin near the stone ramparts
                let h = coord_hash(ax, DUELS_FLOOR_Y, az, 223) % 10;
                match h {
                    0..=2 => mossy_brick,
                    3 => mossy_cobble,
                    4..=5 => andesite,
                    6 => cracked_brick,
                    _ => stone_brick,
                }
            } else {
                // Main stone-brick & andesite paving (100% symmetric across quadrants)
                let h = coord_hash(ax, DUELS_FLOOR_Y, az, 202) % 10;
                match h {
                    0..=4 => stone_brick,
                    5..=6 => andesite,
                    7..=8 => cracked_brick,
                    _ => mossy_brick,
                }
            };
            canvas.set(x, DUELS_FLOOR_Y, z, mat);
        }
    }

    // Flush medieval spawn pads at Spawn A (0, 64, -17) and Spawn B (0, 64, 17).
    for sz in [-17i32, 17] {
        for dx in -1i32..=1 {
            for dz in -1i32..=1 {
                let mat = if dx == 0 && dz == 0 {
                    chiseled_brick
                } else {
                    polished_andesite
                };
                canvas.set(dx, DUELS_FLOOR_Y, sz + dz, mat);
            }
        }
    }

    // 3. Stone Brick & Oak Log courtyard ramparts (y = 65..=73) + outer oak-leaf trellises.
    let frames = four_wall_frames();
    let post_positions = [-21i32, -15, -9, -3, 3, 9, 15, 21];
    let bay_centers = [-18i32, -12, -6, 0, 6, 12, 18];

    for frame in &frames {
        // Lower dado (y = 65..=66) & upper rampart parapet (y = 72..=73)
        for along in -22i32..=22 {
            let weathered_lower = if coord_hash(along.abs(), 65, 23, 241).is_multiple_of(5) {
                mossy_cobble
            } else {
                cobble
            };
            let weathered_brick = match coord_hash(along.abs(), 66, 23, 251) % 6 {
                0 => mossy_brick,
                1 => cracked_brick,
                _ => stone_brick,
            };

            frame.set(&mut canvas, 23, 1, along, weathered_lower);
            frame.set(&mut canvas, 23, 2, along, weathered_brick);
            frame.set(&mut canvas, 24, 1, along, cobble);
            frame.set(&mut canvas, 24, 2, along, stone_brick);
            frame.set(&mut canvas, 25, 1, along, cobble);
            frame.set(&mut canvas, 25, 2, along, weathered_brick);

            // Horizontal Oak Log timber tie-beam at depth = 24, dy = 7 (y = 71)
            frame.set_log(&mut canvas, 24, 7, along, block::LOG, 0, LocalAxis::Side);

            // Parapet walkway & crenellations (dy = 8..=9 => y = 72..=73)
            frame.set(&mut canvas, 23, 8, along, stone_brick);
            if along.rem_euclid(2) == 0 {
                frame.set(&mut canvas, 23, 9, along, stone_brick);
                frame.set(&mut canvas, 25, 9, along, stone_brick_slab_bot);
            } else {
                frame.set(&mut canvas, 25, 9, along, stone_brick);
            }
            frame.set(&mut canvas, 24, 8, along, spruce_planks);
            frame.set(&mut canvas, 25, 8, along, stone_brick);
            frame.set(&mut canvas, 26, 8, along, stone_brick_slab_top);
        }

        // Oak Log vertical timber posts at every bay divider (y = 65..=73).
        for &p in &post_positions {
            for dy in 1i32..=8 {
                frame.set(&mut canvas, 23, dy, p, oak_log_y);
                frame.set(&mut canvas, 24, dy, p, stone_brick);
                frame.set(&mut canvas, 25, dy, p, oak_log_y);
            }
            frame.set(&mut canvas, 23, 9, p, chiseled_brick);
            frame.set(&mut canvas, 24, 9, p, stone_brick_slab_bot);
            frame.set(&mut canvas, 25, 9, p, chiseled_brick);
        }

        // 7 arched medieval bays with Sea Lantern / Glowstone sconces & outer oak-leaf trellises.
        for (bay_i, &c) in bay_centers.iter().enumerate() {
            let sconce_light = if bay_i % 2 == 0 {
                sea_lantern
            } else {
                glowstone
            };

            // Solid rear masonry wall at depth = 25 (dy = 3..=7 => y = 67..=71)
            for off in -2i32..=2 {
                for dy in 3i32..=7 {
                    let mat = if off == 0 && (dy == 4 || dy == 7) {
                        sconce_light
                    } else if dy == 3 {
                        cobble
                    } else {
                        match coord_hash((c + off).abs(), dy, 25, 263) % 7 {
                            0 => mossy_brick,
                            1 => cracked_brick,
                            _ => stone_brick,
                        }
                    };
                    frame.set(&mut canvas, 25, dy, c + off, mat);
                }
            }

            // Recessed timber & stone arch framing at depth = 24 (dy = 3..=6 => y = 67..=70)
            frame.set(&mut canvas, 24, 3, c - 2, stone_brick);
            frame.set(&mut canvas, 24, 4, c - 2, stone_brick);
            frame.set(&mut canvas, 24, 5, c - 2, mossy_brick);
            frame.set_stair(
                &mut canvas,
                24,
                6,
                c - 2,
                block::OAK_STAIRS,
                LocalDir::Left,
                true,
            );
            frame.set_stair(
                &mut canvas,
                24,
                6,
                c - 1,
                block::STONE_BRICK_STAIRS,
                LocalDir::Left,
                true,
            );
            frame.set(&mut canvas, 24, 6, c, chiseled_brick);
            frame.set_stair(
                &mut canvas,
                24,
                6,
                c + 1,
                block::STONE_BRICK_STAIRS,
                LocalDir::Right,
                true,
            );
            frame.set_stair(
                &mut canvas,
                24,
                6,
                c + 2,
                block::OAK_STAIRS,
                LocalDir::Right,
                true,
            );
            frame.set(&mut canvas, 24, 5, c + 2, mossy_brick);
            frame.set(&mut canvas, 24, 4, c + 2, stone_brick);
            frame.set(&mut canvas, 24, 3, c + 2, stone_brick);

            // Recessed medieval sconce pedestal + iron grille at depth = 24
            frame.set(&mut canvas, 24, 3, c, cobble_wall);
            frame.set(&mut canvas, 24, 4, c, iron_bars);

            // Decorative Oak-Leaf Trellises strictly behind the perimeter wall (depth = 25..=26)!
            for &side_off in &[-1i32, 1] {
                for dy in 2i32..=7 {
                    frame.set(&mut canvas, 26, dy, c + side_off, oak_fence);
                }
            }
            for off in -2i32..=2 {
                let leaf_a = if (off + bay_i as i32) % 2 == 0 {
                    oak_leaves
                } else {
                    spruce_leaves
                };
                frame.set(&mut canvas, 26, 9, c + off, leaf_a);
                if off.abs() <= 1 {
                    frame.set(&mut canvas, 26, 10, c + off, oak_leaves);
                    frame.set(&mut canvas, 25, 10, c + off, leaf_a);
                }
                if off == 0 {
                    frame.set(&mut canvas, 26, 11, c, oak_leaves);
                }
            }
        }
    }

    // 4. Four Fortified Medieval Corner Watchtower Pillars (|x|, |z| ∈ [23..=26], peaking at y = 78).
    for &(sx, sz) in &[(-1i32, -1i32), (1, -1), (-1, 1), (1, 1)] {
        // Inner watchtower corner post at (23*sx, 65..=73, 23*sz) — above 73 sealed with BARRIER.
        for y in 65i32..=73 {
            let mat = if y == 65 || y == 73 {
                chiseled_brick
            } else {
                oak_log_y
            };
            canvas.set(sx * 23, y, sz * 23, mat);
        }

        // Watchtower shaft across |x|, |z| ∈ [24..=26] rising from y = 65 to y = 78
        for dx in 23i32..=26 {
            for dz in 23i32..=26 {
                if dx == 23 && dz == 23 {
                    continue;
                }
                let wx = sx * dx;
                let wz = sz * dz;
                let is_inner_23 = dx == 23 || dz == 23;
                let max_y = if is_inner_23 { 73 } else { 77 };
                let is_corner_post = (dx == 24 || dx == 26) && (dz == 24 || dz == 26);

                for y in 65i32..=max_y {
                    let mat = if is_inner_23 {
                        if y == 65 {
                            cobble
                        } else if y == 73 {
                            chiseled_brick
                        } else {
                            stone_brick
                        }
                    } else if is_corner_post {
                        match y {
                            65 | 72 | 76 => chiseled_brick,
                            77 => {
                                if dx == 24 && dz == 24 {
                                    BlockState::AIR // reserved for heraldic banner
                                } else {
                                    stone_brick_slab_bot
                                }
                            }
                            _ => oak_log_y,
                        }
                    } else if dx == 25 && dz == 25 {
                        // Central watchtower lantern core
                        match y {
                            74 | 75 => sea_lantern,
                            76 => spruce_planks,
                            77 => glowstone,
                            _ => stone_brick,
                        }
                    } else {
                        // Watchtower face midpoints (arrow slits & crenellated embrasures)
                        match y {
                            65 => cobble,
                            74 | 75 => iron_bars,
                            77 => stone_brick_slab_bot,
                            _ => stone_brick,
                        }
                    };
                    if !mat.is_air() {
                        canvas.set(wx, y, wz, mat);
                    }
                }
            }
        }

        // Watchtower pinnacle & heraldic forest-green banner
        canvas.set(sx * 25, 78, sz * 25, stone_brick_slab_bot);
        let rot: u8 = match (sx, sz) {
            (-1, -1) => 14,
            (1, -1) => 2,
            (-1, 1) => 10,
            _ => 6,
        };
        canvas.place_standing_banner(
            BlockPos::new(sx * 24, 77, sz * 24),
            rot,
            13, // Green banner with gold border & cross
            &[("bo", 4), ("cr", 4)],
        );
    }

    wrap_built_arena(ALL_DUELS_MAPS[1], canvas)
}

// ================================================================================================
// 3. TEMPLE — Desert Sandstone Temple / 沙漠神殿
// ================================================================================================

fn build_temple() -> BuiltDuelsArena {
    let mut canvas = MapCanvas::new(biome::DESERT);

    let sand_raw = BlockState::new(block::SANDSTONE, 0);
    let sand_chiseled = BlockState::new(block::SANDSTONE, 1);
    let sand_smooth = BlockState::new(block::SANDSTONE, 2);
    let red_sand_chiseled = BlockState::new(block::RED_SANDSTONE, 1);
    let red_sand_smooth = BlockState::new(block::RED_SANDSTONE, 2);
    let orange_clay = BlockState::new(block::STAINED_HARDENED_CLAY, 1);
    let yellow_clay = BlockState::new(block::STAINED_HARDENED_CLAY, 4);
    let cyan_clay = BlockState::new(block::STAINED_HARDENED_CLAY, 9);
    let blue_clay = BlockState::new(block::STAINED_HARDENED_CLAY, 11);
    let hardened_clay = BlockState::new(block::HARDENED_CLAY, 0);
    let gold = BlockState::new(block::GOLD_BLOCK, 0);
    let lapis = BlockState::new(block::LAPIS_BLOCK, 0);
    let sea_lantern = BlockState::new(block::SEA_LANTERN, 0);
    let glowstone = BlockState::new(block::GLOWSTONE, 0);
    let sand_slab_bot = BlockState::new(block::STONE_SLAB, 1);
    let red_slab_bot = BlockState::new(block::STONE_SLAB2, 0);

    // 1. Solid foundation (y = 62 bedrock, y = 63 sandstone).
    fill_base_foundation(&mut canvas, DUELS_OUTER_EXTENT, sand_raw);

    // 2. Flat 100% solid full-cube Desert Temple floor at y = 64 with flush geometric Orange & Blue carpet.
    for x in -DUELS_OUTER_EXTENT..=DUELS_OUTER_EXTENT {
        for z in -DUELS_OUTER_EXTENT..=DUELS_OUTER_EXTENT {
            let ax = x.abs();
            let az = z.abs();
            let cheb = ax.max(az);
            let manhattan = ax + az;

            let mat = if cheb >= 23 {
                sand_raw
            } else if cheb == 22 {
                red_sand_smooth
            } else if cheb == 21 {
                sand_chiseled
            } else if cheb <= 14 {
                // Grand flush-inlaid Desert Temple geometric carpet ([-14..=14, -14..=14])
                if cheb == 14 {
                    if ax == 14 && az == 14 {
                        blue_clay
                    } else {
                        orange_clay
                    }
                } else if cheb == 13 {
                    if ax == 0 || az == 0 {
                        orange_clay
                    } else {
                        blue_clay
                    }
                } else if cheb == 12 {
                    sand_smooth
                } else if ax == 0 && az == 0 {
                    lapis
                } else if manhattan == 1 {
                    gold
                } else if manhattan == 2 {
                    orange_clay
                } else if manhattan == 3 {
                    sand_smooth
                } else if manhattan == 4 {
                    blue_clay
                } else if manhattan == 5 || manhattan == 6 {
                    if ax == 0 || az == 0 {
                        orange_clay
                    } else if ax == az {
                        cyan_clay
                    } else {
                        sand_smooth
                    }
                } else if manhattan == 8 {
                    orange_clay
                } else if manhattan == 9 {
                    blue_clay
                } else if ax >= 7 && az >= 7 {
                    // Geometric corner square medallions inside the carpet
                    let lx = (ax - 9).abs();
                    let lz = (az - 9).abs();
                    let lc = lx.max(lz);
                    match lc {
                        0 => blue_clay,
                        1 => orange_clay,
                        _ => sand_chiseled,
                    }
                } else if ax == 0 || az == 0 {
                    if cheb % 2 == 0 {
                        orange_clay
                    } else {
                        sand_chiseled
                    }
                } else if ax == az {
                    yellow_clay
                } else if (ax + az) % 4 == 0 {
                    hardened_clay
                } else {
                    sand_smooth
                }
            } else {
                // Outer temple courtyard floor (cheb ∈ [15..=20])
                if ax == 0 || az == 0 {
                    if cheb % 2 == 0 {
                        blue_clay
                    } else {
                        orange_clay
                    }
                } else if ax == 1 || az == 1 {
                    sand_chiseled
                } else if ax >= 16 && az >= 16 && ax == az {
                    orange_clay
                } else {
                    sand_smooth
                }
            };
            canvas.set(x, DUELS_FLOOR_Y, z, mat);
        }
    }

    // Flush temple spawn pads at Spawn A (0, 64, -17) and Spawn B (0, 64, 17).
    for sz in [-17i32, 17] {
        for dx in -1i32..=1 {
            for dz in -1i32..=1 {
                let mat = if dx == 0 && dz == 0 {
                    blue_clay
                } else if dx.abs() == 1 && dz.abs() == 1 {
                    orange_clay
                } else {
                    sand_chiseled
                };
                canvas.set(dx, DUELS_FLOOR_Y, sz + dz, mat);
            }
        }
    }

    // 3. Sandstone & Terracotta Temple perimeter walls (y = 65..=73) + stepped pyramid parapets.
    let frames = four_wall_frames();
    let pylon_positions = [-21i32, -15, -9, -3, 3, 9, 15, 21];
    let bay_centers = [-18i32, -12, -6, 0, 6, 12, 18];

    for frame in &frames {
        // Temple base plinth (y = 65..=66) & upper temple frieze (y = 72..=73)
        for along in -22i32..=22 {
            frame.set(&mut canvas, 23, 1, along, red_sand_smooth);
            frame.set(
                &mut canvas,
                23,
                2,
                along,
                if pylon_positions.contains(&along) {
                    sand_chiseled
                } else {
                    sand_smooth
                },
            );
            frame.set(&mut canvas, 24, 1, along, sand_raw);
            frame.set(&mut canvas, 24, 2, along, orange_clay);
            frame.set(&mut canvas, 25, 1, along, red_sand_smooth);
            frame.set(&mut canvas, 25, 2, along, sand_raw);

            // Continuous frieze at y = 72 (dy = 8)
            frame.set(
                &mut canvas,
                23,
                8,
                along,
                if along.rem_euclid(3) == 0 {
                    orange_clay
                } else {
                    sand_smooth
                },
            );
            frame.set(&mut canvas, 24, 8, along, sand_smooth);
            frame.set(&mut canvas, 25, 8, along, red_sand_smooth);
            frame.set(&mut canvas, 26, 8, along, sand_slab_bot);

            // Stepped parapet cresting at y = 73 (dy = 9)
            if pylon_positions.contains(&along) || bay_centers.contains(&along) {
                frame.set(&mut canvas, 23, 9, along, sand_chiseled);
            }
        }

        // Hieroglyphic Sandstone temple pylons (y = 65..=73) with exterior buttress ribs.
        for &p in &pylon_positions {
            for dy in 3i32..=7 {
                let mat = match dy {
                    4 | 6 => sand_chiseled,
                    7 => orange_clay,
                    _ => sand_smooth,
                };
                frame.set(&mut canvas, 23, dy, p, mat);
                frame.set(&mut canvas, 24, dy, p, sand_smooth);
                frame.set(&mut canvas, 25, dy, p, sand_raw);
            }
            frame.set(&mut canvas, 23, 8, p, blue_clay);
            frame.set(&mut canvas, 23, 9, p, sand_chiseled);
            for dy in 1i32..=9 {
                frame.set(
                    &mut canvas,
                    26,
                    dy,
                    p,
                    if dy == 1 || dy == 7 {
                        red_sand_smooth
                    } else {
                        sand_smooth
                    },
                );
            }
            frame.set(&mut canvas, 26, 10, p, red_slab_bot);
        }

        // 7 desert temple niches with terracotta glyphs, Sea Lantern/Glowstone shrines & stepped pyramid parapets.
        for (bay_i, &c) in bay_centers.iter().enumerate() {
            let shrine_light = if c == 0 || bay_i % 2 == 0 {
                sea_lantern
            } else {
                glowstone
            };

            // Rear desert temple glyph wall at depth = 25 (dy = 3..=7 => y = 67..=71)
            for off in -2i32..=2 {
                for dy in 3i32..=7 {
                    let mat = if off == 0 && dy == 4 {
                        shrine_light
                    } else if off == 0 && dy == 5 {
                        blue_clay
                    } else if (off.abs() == 1 && (dy == 4 || dy == 5)) || (off == 0 && dy == 3) {
                        orange_clay
                    } else if dy == 7 {
                        red_sand_smooth
                    } else {
                        sand_smooth
                    };
                    frame.set(&mut canvas, 25, dy, c + off, mat);
                }
            }

            // Recessed sandstone lintel & stepped corbel framing at depth = 24
            frame.set(&mut canvas, 24, 3, c - 2, red_sand_chiseled);
            frame.set(&mut canvas, 24, 4, c - 2, sand_chiseled);
            frame.set(&mut canvas, 24, 5, c - 2, sand_smooth);
            frame.set_stair(
                &mut canvas,
                24,
                6,
                c - 2,
                block::SANDSTONE_STAIRS,
                LocalDir::Left,
                true,
            );
            frame.set(&mut canvas, 24, 7, c - 2, sand_smooth);
            frame.set_stair(
                &mut canvas,
                24,
                7,
                c - 1,
                block::RED_SANDSTONE_STAIRS,
                LocalDir::Left,
                true,
            );
            frame.set(&mut canvas, 24, 7, c, blue_clay);
            frame.set_stair(
                &mut canvas,
                24,
                7,
                c + 1,
                block::RED_SANDSTONE_STAIRS,
                LocalDir::Right,
                true,
            );
            frame.set(&mut canvas, 24, 7, c + 2, sand_smooth);
            frame.set_stair(
                &mut canvas,
                24,
                6,
                c + 2,
                block::SANDSTONE_STAIRS,
                LocalDir::Right,
                true,
            );
            frame.set(&mut canvas, 24, 5, c + 2, sand_smooth);
            frame.set(&mut canvas, 24, 4, c + 2, sand_chiseled);
            frame.set(&mut canvas, 24, 3, c + 2, red_sand_chiseled);

            // Stepped pyramid parapet atop each bay (depth = 24..=26, dy = 9..=11 => y = 73..=75)
            for off in -2i32..=2 {
                frame.set(&mut canvas, 24, 9, c + off, sand_smooth);
                frame.set(&mut canvas, 25, 9, c + off, sand_raw);
            }
            for off in -1i32..=1 {
                frame.set(&mut canvas, 25, 10, c + off, orange_clay);
                frame.set(&mut canvas, 26, 10, c + off, sand_smooth);
            }
            frame.set(
                &mut canvas,
                25,
                11,
                c,
                if c == 0 { gold } else { red_sand_smooth },
            );
            frame.set(&mut canvas, 26, 11, c, sand_slab_bot);

            // Grand ceremonial cardinal temple gateway crest at center bay (c == 0)
            if c == 0 {
                frame.set(&mut canvas, 25, 12, 0, sea_lantern);
                frame.place_banner(
                    &mut canvas,
                    24,
                    10,
                    0,
                    LocalDir::Back,
                    1, // Orange desert temple banner with blue diamond & gold border
                    &[("bo", 4), ("mr", 11)],
                );
            }
        }
    }

    // 4. Four Monumental Tapered Corner Obelisk Pillars (|x|, |z| ∈ [23..=26], peaking at y = 78).
    for &(sx, sz) in &[(-1i32, -1i32), (1, -1), (-1, 1), (1, 1)] {
        // Inner corner plinth & lower obelisk edge at (23*sx, 65..=73, 23*sz)
        for y in 65i32..=73 {
            let mat = match y {
                65 | 72 => red_sand_smooth,
                68 | 73 => orange_clay,
                70 => blue_clay,
                _ => sand_chiseled,
            };
            canvas.set(sx * 23, y, sz * 23, mat);
        }

        // Broad obelisk pedestal (y = 65..=73) across [23..=26] x [23..=26]
        for dx in 23i32..=26 {
            for dz in 23i32..=26 {
                if dx == 23 && dz == 23 {
                    continue;
                }
                let wx = sx * dx;
                let wz = sz * dz;
                let is_inner_23 = dx == 23 || dz == 23;
                let max_y = if is_inner_23 { 73 } else { 74 };

                for y in 65i32..=max_y {
                    let mat = if is_inner_23 {
                        match y {
                            65 => red_sand_smooth,
                            68 | 72 => orange_clay,
                            73 => sand_chiseled,
                            _ => sand_smooth,
                        }
                    } else if dx == 25 && dz == 25 {
                        // Obelisk core
                        match y {
                            70 | 73 => glowstone,
                            _ => sand_smooth,
                        }
                    } else {
                        match y {
                            65 | 66 => red_sand_smooth,
                            69 => orange_clay,
                            70 if dx == 25 || dz == 25 => glowstone,
                            71 => sand_chiseled,
                            72 => blue_clay,
                            73 if dx == 25 || dz == 25 => sea_lantern,
                            74 if (dx == 24 || dx == 26) && (dz == 24 || dz == 26) => sand_slab_bot,
                            74 => sand_smooth,
                            _ => sand_smooth,
                        }
                    };
                    canvas.set(wx, y, wz, mat);
                }
            }
        }

        // Upper tapered obelisk spire centered at (25*sx, 75..=78, 25*sz) (strictly inside |x|,|z| ∈ [24..=26]!)
        for &(ox, oz) in &[(-1i32, 0), (1, 0), (0, -1), (0, 1)] {
            canvas.set(sx * 25 + ox, 75, sz * 25 + oz, orange_clay);
            canvas.set(sx * 25 + ox, 76, sz * 25 + oz, red_slab_bot);
        }
        canvas.set(sx * 25, 75, sz * 25, sea_lantern);
        canvas.set(sx * 25, 76, sz * 25, sand_chiseled);
        canvas.set(sx * 25, 77, sz * 25, gold);
        canvas.set(sx * 25, 78, sz * 25, glowstone);
    }

    wrap_built_arena(ALL_DUELS_MAPS[2], canvas)
}

fn clear_region_dir(world_dir: &Path) -> Result<(), AnvilError> {
    let region_dir = world_dir.join("region");
    if region_dir.exists() {
        for entry in fs::read_dir(&region_dir)? {
            let entry = entry?;
            if entry.path().extension().and_then(|e| e.to_str()) == Some("mca") {
                fs::remove_file(entry.path())?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::map_builder::inspect_world_stats;
    use std::path::PathBuf;

    fn assert_world_duels_invariants(world: &World, slug: &str) {
        // 1. 100% solid full-cube y = 64 floor across [-21..=21, -21..=21] (and [-22..=22, -22..=22])
        for x in -DUELS_FLOOR_HALF_EXTENT..=DUELS_FLOOR_HALF_EXTENT {
            for z in -DUELS_FLOOR_HALF_EXTENT..=DUELS_FLOOR_HALF_EXTENT {
                let floor = world.get_block(BlockPos::new(x, DUELS_FLOOR_Y, z));
                assert!(
                    is_pvp_floor_cube(floor.block_id()),
                    "[{slug}] non-full-cube floor at ({x}, {DUELS_FLOOR_Y}, {z}): {floor:?}"
                );
                assert_ne!(
                    floor.block_id(),
                    block::AIR,
                    "[{slug}] air hole in floor at ({x}, {DUELS_FLOOR_Y}, {z})"
                );
                assert_ne!(
                    floor.block_id(),
                    block::WATER,
                    "[{slug}] water in floor at ({x}, {DUELS_FLOOR_Y}, {z})"
                );
                assert_ne!(
                    floor.block_id(),
                    block::FIRE,
                    "[{slug}] fire in floor at ({x}, {DUELS_FLOOR_Y}, {z})"
                );
                // Solid sub-floor at y = 62..=63
                for sub_y in [DUELS_FLOOR_Y - 2, DUELS_FLOOR_Y - 1] {
                    let sub = world.get_block(BlockPos::new(x, sub_y, z));
                    assert!(
                        is_pvp_floor_cube(sub.block_id()),
                        "[{slug}] missing solid sub-floor at ({x}, {sub_y}, {z}): {sub:?}"
                    );
                }
            }
        }

        // 2. 100% clear air y = 65..=76 across [-21..=21, -21..=21] (plus up to y = 78 across [-22..=22])
        for x in -DUELS_PLAYABLE_HALF_EXTENT..=DUELS_PLAYABLE_HALF_EXTENT {
            for z in -DUELS_PLAYABLE_HALF_EXTENT..=DUELS_PLAYABLE_HALF_EXTENT {
                for y in (DUELS_FLOOR_Y + 1)..=DUELS_PLAYABLE_MAX_Y {
                    let st = world.get_block(BlockPos::new(x, y, z));
                    assert!(
                        st.is_air(),
                        "[{slug}] expected clear air at ({x}, {y}, {z}), found {st:?}"
                    );
                }
            }
        }

        // Explicit spawn_a, spawn_b, and spectator_spawn checks
        for &(sx, sy, sz, _, _) in &[DUELS_SPAWN_A, DUELS_SPAWN_B, DUELS_SPECTATOR_SPAWN] {
            let bx = sx.floor() as i32;
            let by = sy.floor() as i32;
            let bz = sz.floor() as i32;
            assert!(
                world.get_block(BlockPos::new(bx, by, bz)).is_air(),
                "[{slug}] spawn feet obstructed at ({bx}, {by}, {bz})"
            );
            assert!(
                world.get_block(BlockPos::new(bx, by + 1, bz)).is_air(),
                "[{slug}] spawn head obstructed at ({bx}, {}, {bz})",
                by + 1
            );
        }

        // 3. Unbroken perimeter wall at max(|x|, |z|) == 23 for y = 65..=78
        for x in -DUELS_WALL_INNER..=DUELS_WALL_INNER {
            for z in -DUELS_WALL_INNER..=DUELS_WALL_INNER {
                if x.abs().max(z.abs()) != DUELS_WALL_INNER {
                    continue;
                }
                for y in (DUELS_FLOOR_Y + 1)..DUELS_BARRIER_CEILING_Y {
                    let st = world.get_block(BlockPos::new(x, y, z));
                    assert!(
                        is_full_standable_solid(st.block_id()),
                        "[{slug}] perimeter wall gap at ({x}, {y}, {z}): {st:?}"
                    );
                }
            }
        }

        // 4. Unbroken BARRIER ceiling at y = 79 across [-23..=23, -23..=23]
        for x in -DUELS_WALL_INNER..=DUELS_WALL_INNER {
            for z in -DUELS_WALL_INNER..=DUELS_WALL_INNER {
                let st = world.get_block(BlockPos::new(x, DUELS_BARRIER_CEILING_Y, z));
                assert_eq!(
                    st.block_id(),
                    block::BARRIER,
                    "[{slug}] ceiling barrier gap at ({x}, {DUELS_BARRIER_CEILING_Y}, {z}): {st:?}"
                );
            }
        }
    }

    #[test]
    fn all_three_duels_arenas_satisfy_pvp_geometry_containment_and_budget() {
        let mut palettes: Vec<HashSet<u16>> = Vec::new();
        for spec in ALL_DUELS_MAPS {
            let built = build_duels_arena_data(spec.slug).unwrap();
            let min_light = validate_duels_arena(&built).unwrap();
            assert!(
                min_light >= 14,
                "[{}] expected bright floor skylight >= 14, got {min_light}",
                spec.slug
            );

            // Verify exact standardized coordinates & 34-block PvP spacing
            assert_eq!(built.bounds_min, BlockPos::new(-21, 64, -21));
            assert_eq!(built.bounds_max, BlockPos::new(21, 76, 21));
            assert_eq!(built.spawn_a, (0.5, 65.0, -16.5, 0.0, 0.0));
            assert_eq!(built.spawn_b, (0.5, 65.0, 17.5, 180.0, 0.0));
            assert_eq!(built.spectator_spawn, (0.5, 72.0, 0.5, 0.0, 45.0));
            assert!((built.void_y - 50.0).abs() < f64::EPSILON);
            let spawn_dist = (built.spawn_b.0 - built.spawn_a.0)
                .hypot(built.spawn_b.2 - built.spawn_a.2);
            assert!((spawn_dist - 34.0).abs() < 1e-6);

            // Flush to an in-memory world and verify exact chunk count (16) and all invariants
            let world = World::new(
                format!("test_{}", spec.slug),
                Arc::new(EmptyGenerator::new()),
                None,
                Difficulty::Normal,
                Dimension::Overworld,
            );
            built.canvas.flush_to_world(&world);
            assert_eq!(
                world.loaded_chunk_count(),
                DUELS_EXPECTED_CHUNKS,
                "[{}] expected 4x4 = 16 chunks",
                spec.slug
            );
            assert_world_duels_invariants(&world, spec.slug);

            let ids = built.canvas.unique_block_ids();
            assert!(
                ids.len() >= 10,
                "[{}] expected rich material palette (>= 10 block IDs), got {}",
                spec.slug,
                ids.len()
            );
            assert!(ids.contains(&block::BARRIER));
            palettes.push(ids);
        }

        // Verify all 3 themes are visually distinct (distinct block palettes)
        for i in 0..palettes.len() {
            for j in (i + 1)..palettes.len() {
                assert_ne!(
                    palettes[i], palettes[j],
                    "Duels arenas {} and {} must use distinct material palettes",
                    ALL_DUELS_MAPS[i].slug, ALL_DUELS_MAPS[j].slug
                );
            }
        }

        // Verify signature architectural features of each arena theme
        let colosseum = build_duels_arena_data("colosseum").unwrap();
        assert!(colosseum.canvas.unique_block_ids().contains(&block::SANDSTONE));
        assert!(colosseum.canvas.unique_block_ids().contains(&block::STONE_BRICK));
        assert!(colosseum.canvas.unique_block_ids().contains(&block::GLOWSTONE));
        // Red North corners vs Blue South corners
        assert_eq!(
            colosseum.canvas.get(-23, 66, -23),
            BlockState::new(block::STAINED_HARDENED_CLAY, 14)
        );
        assert_eq!(
            colosseum.canvas.get(23, 66, 23),
            BlockState::new(block::STAINED_HARDENED_CLAY, 11)
        );

        let courtyard = build_duels_arena_data("courtyard").unwrap();
        assert!(courtyard.canvas.unique_block_ids().contains(&block::STONE_BRICK));
        assert!(courtyard.canvas.unique_block_ids().contains(&block::LOG));
        assert!(courtyard.canvas.unique_block_ids().contains(&block::LEAVES));
        assert!(courtyard.canvas.unique_block_ids().contains(&block::SEA_LANTERN));
        // Outer oak-leaf trellises strictly outside playable bounds (max(|x|,|z|) >= 25)
        for (&pos, &st) in &courtyard.canvas.blocks {
            if st.block_id() == block::LEAVES {
                assert!(
                    pos.x.abs().max(pos.z.abs()) >= 25,
                    "courtyard leaves leaked inside perimeter at {pos:?}"
                );
            }
        }

        let temple = build_duels_arena_data("temple").unwrap();
        assert!(temple.canvas.unique_block_ids().contains(&block::SANDSTONE));
        assert!(temple.canvas.unique_block_ids().contains(&block::STAINED_HARDENED_CLAY));
        assert!(temple.canvas.unique_block_ids().contains(&block::SEA_LANTERN));
        // Flush orange & blue terracotta carpet inlaid at y = 64
        assert_eq!(
            temple.canvas.get(14, DUELS_FLOOR_Y, 0),
            BlockState::new(block::STAINED_HARDENED_CLAY, 1)
        );
        assert_eq!(
            temple.canvas.get(13, DUELS_FLOOR_Y, 1),
            BlockState::new(block::STAINED_HARDENED_CLAY, 11)
        );
        // Corner obelisk gold/glowstone finials
        for &(sx, sz) in &[(-1, -1), (1, -1), (-1, 1), (1, 1)] {
            assert_eq!(
                temple.canvas.get(sx * 25, 77, sz * 25),
                BlockState::new(block::GOLD_BLOCK, 0)
            );
            assert_eq!(
                temple.canvas.get(sx * 25, 78, sz * 25),
                BlockState::new(block::GLOWSTONE, 0)
            );
        }
    }

    #[test]
    fn duels_maps_tempdir_anvil_roundtrip_readonly() {
        let dir = tempfile::tempdir().unwrap();
        let reports = build_all_duels_maps(dir.path()).unwrap();
        assert_eq!(reports.len(), 3);

        for report in &reports {
            assert_eq!(report.chunk_count, DUELS_EXPECTED_CHUNKS);
            let arena_dir = dir.path().join(report.slug);
            let (chunks, ids) = inspect_world_stats(&arena_dir).unwrap();
            assert_eq!(chunks, DUELS_EXPECTED_CHUNKS);
            assert_eq!(ids.len(), report.unique_block_ids);

            let ro_world = World::new_readonly(
                format!("ro_{}", report.slug),
                Arc::new(EmptyGenerator::new()),
                Some(AnvilStorage::new(&arena_dir)),
                Difficulty::Normal,
                Dimension::Overworld,
            );
            assert!(ro_world.is_read_only());
            ro_world.prewarm_existing_chunks().unwrap();
            assert_eq!(ro_world.loaded_chunk_count(), DUELS_EXPECTED_CHUNKS);
            assert_world_duels_invariants(&ro_world, report.slug);

            // Confirm read-only world never persists combat block edits back to disk
            let test_pos = BlockPos::new(0, 65, 0);
            ro_world.set_block(test_pos, BlockState::new(block::FIRE, 0));
            assert_eq!(ro_world.save_all_dirty().unwrap(), 0);
            drop(ro_world);

            let check_world = World::new_readonly(
                format!("ro_verify_{}", report.slug),
                Arc::new(EmptyGenerator::new()),
                Some(AnvilStorage::new(&arena_dir)),
                Difficulty::Normal,
                Dimension::Overworld,
            );
            assert_eq!(check_world.get_block(test_pos), BlockState::AIR);
        }
    }

    #[test]
    fn on_disk_duels_maps_roundtrip_via_world_new_readonly() {
        let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();
        let duels_root = repo_root.join("maps/duels");

        for spec in ALL_DUELS_MAPS {
            let arena_dir = duels_root.join(spec.slug);
            assert!(
                arena_dir.join("region").is_dir(),
                "missing generated Duels map directory: {}",
                arena_dir.display()
            );

            let (disk_chunks, disk_ids) = inspect_world_stats(&arena_dir).unwrap();
            assert_eq!(
                disk_chunks, DUELS_EXPECTED_CHUNKS,
                "maps/duels/{} expected 16 chunks, got {disk_chunks}",
                spec.slug
            );
            assert!(
                disk_ids.len() >= 10,
                "maps/duels/{} block variety too low: {}",
                spec.slug,
                disk_ids.len()
            );
            assert!(
                disk_ids.contains(&block::BARRIER),
                "maps/duels/{} missing BARRIER containment blocks",
                spec.slug
            );

            let ro_world = World::new_readonly(
                format!("disk_duels_{}", spec.slug),
                Arc::new(EmptyGenerator::new()),
                Some(AnvilStorage::new(&arena_dir)),
                Difficulty::Normal,
                Dimension::Overworld,
            );
            assert!(ro_world.is_read_only());
            ro_world.prewarm_existing_chunks().unwrap();
            assert_eq!(ro_world.loaded_chunk_count(), DUELS_EXPECTED_CHUNKS);
            assert_world_duels_invariants(&ro_world, spec.slug);
        }
    }
}
