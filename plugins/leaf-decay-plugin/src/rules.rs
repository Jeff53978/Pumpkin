//! Which leaves may go after a log was cut. Pure functions over a block lookup.
//!
//! The central rule is vanilla's: a leaf only decays when it was not placed by a player
//! (`persistent=false`) and no log is within six blocks of it, measured through leaves.
//! This plugin only does that sooner; the extra checks make it do it less often.

use std::collections::{HashMap, HashSet, VecDeque};

pub type Pos = (i32, i32, i32);

/// Vanilla's leaf distance: six steps from a log still holds a leaf.
const REACH: u8 = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cell {
    /// Anything that holds leaves. `natural` is false for stripped logs and bark blocks.
    Log {
        species: u8,
        natural: bool,
    },
    Leaf {
        species: u8,
        persistent: bool,
    },
    /// A block that points at a build.
    ManMade,
    Other,
}

const SPECIES: [&str; 11] = [
    "oak",
    "spruce",
    "birch",
    "jungle",
    "acacia",
    "dark_oak",
    "mangrove",
    "cherry",
    "pale_oak",
    "azalea",
    "flowering_azalea",
];

fn species(name: &str) -> Option<u8> {
    SPECIES
        .iter()
        .position(|known| *known == name)
        .map(|i| i as u8)
}

/// Whether leaves of `leaf` grow on logs of `log` in a generated tree.
fn grows_on(leaf: u8, log: u8) -> bool {
    let (leaf, log) = (SPECIES[leaf as usize], SPECIES[log as usize]);
    leaf == log
        || (log == "oak" && (leaf == "azalea" || leaf == "flowering_azalea"))
        // Jungle bushes are a jungle log under oak leaves.
        || (log == "jungle" && leaf == "oak")
}

const MAN_MADE: &[&str] = &[
    "planks",
    "stairs",
    "slab",
    "glass",
    "wool",
    "carpet",
    "concrete",
    "terracotta",
    "bricks",
    "polished",
    "door",
    "fence",
    "_wall",
    "torch",
    "lantern",
    "chest",
    "barrel",
    "furnace",
    "smoker",
    "crafting_table",
    "_bed",
    "ladder",
    "rail",
    "_sign",
    "banner",
    "scaffolding",
    "redstone",
    "repeater",
    "comparator",
    "hopper",
    "piston",
    "observer",
    "cobblestone",
    "farmland",
    "dirt_path",
];

/// `name` without `minecraft:`, `persistent` as the block state says.
pub fn classify(name: &str, persistent: bool) -> Cell {
    if let Some(kind) = name.strip_suffix("_leaves") {
        return species(kind).map_or(Cell::Other, |species| Cell::Leaf {
            species,
            persistent,
        });
    }
    let stripped = name.starts_with("stripped_");
    let base = name.strip_prefix("stripped_").unwrap_or(name);
    let wood = ["_wood", "_hyphae"].iter().any(|end| base.ends_with(end));
    let trunk = base
        .strip_suffix("_log")
        .or_else(|| base.strip_suffix("_wood"))
        .or_else(|| base.strip_suffix("_hyphae"))
        .or_else(|| {
            base.strip_suffix("_stem")
                .filter(|kind| *kind == "crimson" || *kind == "warped")
        });
    if let Some(kind) = trunk {
        // Nether trunks hold leaves nowhere, but they are still logs to vanilla.
        return Cell::Log {
            species: species(kind).unwrap_or(u8::MAX),
            natural: !stripped && !wood,
        };
    }
    // Moss carpets lie around the trunks in pale gardens and lush caves.
    if MAN_MADE.iter().any(|part| name.contains(part)) && !name.ends_with("moss_carpet") {
        return Cell::ManMade;
    }
    Cell::Other
}

fn neighbours((x, y, z): Pos) -> [Pos; 6] {
    [
        (x - 1, y, z),
        (x + 1, y, z),
        (x, y - 1, z),
        (x, y + 1, z),
        (x, y, z - 1),
        (x, y, z + 1),
    ]
}

/// Whether a log is within vanilla's reach of the leaf at `leaf`.
fn held(leaf: Pos, get: &mut impl FnMut(Pos) -> Cell) -> bool {
    let mut seen = HashSet::from([leaf]);
    let mut queue = VecDeque::from([(leaf, 0u8)]);
    while let Some((pos, steps)) = queue.pop_front() {
        for next in neighbours(pos) {
            if !seen.insert(next) {
                continue;
            }
            match get(next) {
                Cell::Log { .. } => return true,
                // The log has to be at most REACH steps away, so go no further than one less.
                Cell::Leaf { .. } if steps + 1 < REACH => queue.push_back((next, steps + 1)),
                _ => {}
            }
        }
    }
    false
}

/// Whether the leaf at `pos` may still go, for a tree of species `log`.
pub fn may_decay(pos: Pos, log: u8, get: &mut impl FnMut(Pos) -> Cell) -> bool {
    let Cell::Leaf {
        species,
        persistent: false,
    } = get(pos)
    else {
        return false;
    };
    grows_on(species, log)
        && !neighbours(pos).iter().any(|n| get(*n) == Cell::ManMade)
        && !held(pos, get)
}

/// The leaves left without a trunk by cutting the log that was at `cut`, nearest first.
pub fn decaying(cut: Pos, log: u8, get: &mut impl FnMut(Pos) -> Cell) -> Vec<Pos> {
    // A log among planks and glass is a house, not a tree.
    if neighbours(cut).iter().any(|n| get(*n) == Cell::ManMade) {
        return Vec::new();
    }
    let mut cache = HashMap::new();
    let mut cached = |pos: Pos| *cache.entry(pos).or_insert_with(|| get(pos));

    // Only leaves the cut log could have been holding.
    let mut seen = HashSet::from([cut]);
    let mut queue = VecDeque::from([(cut, 0u8)]);
    let mut candidates = Vec::new();
    while let Some((pos, steps)) = queue.pop_front() {
        for next in neighbours(pos) {
            if steps >= REACH || !seen.insert(next) {
                continue;
            }
            if matches!(
                cached(next),
                Cell::Leaf {
                    persistent: false,
                    ..
                }
            ) {
                candidates.push(next);
                queue.push_back((next, steps + 1));
            } else if matches!(cached(next), Cell::Leaf { .. }) {
                queue.push_back((next, steps + 1));
            }
        }
    }
    candidates.retain(|pos| may_decay(*pos, log, &mut cached));
    candidates
}

#[cfg(test)]
mod tests {
    use super::*;

    const OAK: u8 = 0;

    fn world(blocks: &[(Pos, &str)]) -> impl FnMut(Pos) -> Cell + use<> {
        let map: HashMap<Pos, Cell> = blocks
            .iter()
            .map(|(pos, name)| {
                let (name, persistent) = match name.strip_suffix('!') {
                    Some(name) => (name, true),
                    None => (*name, false),
                };
                (*pos, classify(name, persistent))
            })
            .collect();
        move |pos| map.get(&pos).copied().unwrap_or(Cell::Other)
    }

    /// A trunk from y 0 to 3 under a 5x3x5 crown; `skip` logs are already cut.
    fn tree(cut: &[i32], leaf: &'static str) -> Vec<(Pos, &'static str)> {
        let mut blocks = Vec::new();
        for x in -2..=2 {
            for y in 3..=5 {
                for z in -2..=2 {
                    if !(x == 0 && z == 0 && y == 3) {
                        blocks.push(((x, y, z), leaf));
                    }
                }
            }
        }
        blocks.extend(
            (0..=3)
                .filter(|y| !cut.contains(y))
                .map(|y| ((0, y, 0), "oak_log")),
        );
        blocks
    }

    #[test]
    fn nothing_goes_while_the_trunk_holds() {
        let mut get = world(&tree(&[0], "oak_leaves"));
        assert!(decaying((0, 0, 0), OAK, &mut get).is_empty());
    }

    #[test]
    fn the_whole_crown_goes_with_the_last_log() {
        let mut get = world(&tree(&[0, 1, 2, 3], "oak_leaves"));
        assert_eq!(decaying((0, 3, 0), OAK, &mut get).len(), 74);
    }

    #[test]
    fn placed_leaves_stay() {
        let mut get = world(&tree(&[0, 1, 2, 3], "oak_leaves!"));
        assert!(decaying((0, 3, 0), OAK, &mut get).is_empty());
    }

    #[test]
    fn leaves_of_another_kind_stay() {
        let mut get = world(&tree(&[0, 1, 2, 3], "birch_leaves"));
        assert!(decaying((0, 3, 0), OAK, &mut get).is_empty());
    }

    #[test]
    fn a_neighbouring_trunk_keeps_its_leaves() {
        let mut blocks = tree(&[0, 1, 2, 3], "oak_leaves");
        blocks.push(((3, 4, 0), "oak_log"));
        let mut get = world(&blocks);
        let gone = decaying((0, 3, 0), OAK, &mut get);
        assert!(!gone.contains(&(2, 4, 0)));
    }

    #[test]
    fn a_log_in_a_house_changes_nothing() {
        let mut blocks = tree(&[0, 1, 2, 3], "oak_leaves");
        blocks.push(((1, 2, 0), "oak_planks"));
        blocks.push(((0, 2, 1), "glass"));
        let mut get = world(&blocks);
        assert!(decaying((0, 2, 0), OAK, &mut get).is_empty());
    }

    #[test]
    fn leaves_against_a_build_stay() {
        let mut blocks = tree(&[0, 1, 2, 3], "oak_leaves");
        blocks.push(((3, 4, 0), "stone_brick_wall"));
        let mut get = world(&blocks);
        assert!(!decaying((0, 3, 0), OAK, &mut get).contains(&(2, 4, 0)));
    }

    #[test]
    fn six_steps_hold_and_seven_do_not() {
        let mut blocks: Vec<(Pos, &str)> = (1..=7).map(|x| ((x, 0, 0), "oak_leaves")).collect();
        blocks.push(((0, 0, 0), "oak_log"));
        let mut get = world(&blocks);
        assert!(!may_decay((6, 0, 0), OAK, &mut get));
        assert!(may_decay((7, 0, 0), OAK, &mut get));
    }

    #[test]
    fn names() {
        assert_eq!(
            classify("stripped_oak_log", false),
            Cell::Log {
                species: OAK,
                natural: false
            }
        );
        assert_eq!(
            classify("oak_wood", false),
            Cell::Log {
                species: OAK,
                natural: false
            }
        );
        assert_eq!(classify("mushroom_stem", false), Cell::Other);
        assert_eq!(classify("mossy_cobblestone", false), Cell::ManMade);
        assert_eq!(classify("grass_block", false), Cell::Other);
        assert_eq!(classify("bedrock", false), Cell::Other);
        assert_eq!(classify("pale_moss_carpet", false), Cell::Other);
        assert_eq!(classify("red_carpet", false), Cell::ManMade);
    }
}
