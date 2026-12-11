//! Tests for `automap`: `MapReader` against guest memory a test writes, and
//! `AreaMap::edge` and `WallModes` against bytes a test builds.

use std::cell::{Cell, RefCell};

use squire_core::Error;
use squire_core::automap::{
    AREA_MAP_LEN, AreaMap, Edge, Facing, Layout, Location, MapReader, Side, WallModes,
};
use squire_core::games;
use squire_core::mem::{REAL_MODE_LEN, Reader};

struct FakeMemory {
    bytes: RefCell<Vec<u8>>,
    unreadable: Cell<bool>,
}

impl FakeMemory {
    fn new() -> Self {
        FakeMemory {
            bytes: RefCell::new(vec![0; REAL_MODE_LEN]),
            unreadable: Cell::new(false),
        }
    }

    fn put(&self, at: usize, data: &[u8]) {
        self.bytes.borrow_mut()[at..at + data.len()].copy_from_slice(data);
    }
}

impl Reader for FakeMemory {
    fn read(&self, addr: usize, buf: &mut [u8]) -> Result<(), Error> {
        let bytes = self.bytes.borrow();
        let end = addr + buf.len();
        if self.unreadable.get() || end > bytes.len() {
            return Err(Error::Unmapped { addr });
        }
        buf.copy_from_slice(&bytes[addr..end]);
        Ok(())
    }
}

fn layout() -> Layout {
    games::find("champions-of-krynn")
        .unwrap()
        .map
        .expect("Champions of Krynn has a map layout")
}

struct Placed {
    geo: u8,
    area: u8,
    x: u8,
    y: u8,
    dir: u8,
    mode: u8,
    map_at: usize,
}

/// Writes the game's program data at `base`, the way Champions of Krynn
/// keeps it, and an area map where the far pointer says.
fn place_game(mem: &FakeMemory, layout: &Layout, base: isize, p: &Placed, map: &[u8]) {
    let at = |off: usize| (base + off as isize) as usize;
    mem.put(at(layout.id_offset), &layout.id);
    mem.put(at(layout.party_size), &[6]);
    let segment = (p.map_at / 16) as u16;
    let offset = (p.map_at % 16) as u16;
    let mut far = offset.to_le_bytes().to_vec();
    far.extend_from_slice(&segment.to_le_bytes());
    mem.put(at(layout.map_pointer), &far);
    mem.put(at(layout.position), &[p.x, p.y, p.dir]);
    if let Some(geo) = layout.geo {
        mem.put(at(geo), &[p.geo]);
    }
    mem.put(at(layout.area), &[p.area]);
    if let Some(mode) = layout.mode {
        mem.put(at(mode), &[p.mode]);
    }
    mem.put(p.map_at, map);
}

fn throtl_gate() -> Placed {
    Placed {
        geo: 1,
        area: 32,
        x: 7,
        y: 15,
        dir: 0,
        mode: 1,
        map_at: 0x463F0,
    }
}

/// A map whose only wall is the east side of square (3, 4), type 5.
fn one_wall() -> Vec<u8> {
    let mut map = vec![0u8; AREA_MAP_LEN];
    map[4 * 16 + 3] = 0x05;
    map
}

#[test]
fn reads_the_area_the_party_stands_in_and_where_it_stands() {
    let mem = FakeMemory::new();
    // Under DOSBox Staging the program base of Champions of Krynn is -0x10.
    place_game(&mem, &layout(), -0x10, &throtl_gate(), &one_wall());
    let mut reader = MapReader::new(mem, layout());

    let automap = reader.read().unwrap().expect("a map");

    assert_eq!(
        automap.location,
        Location {
            geo: Some(1),
            area: 32,
            x: 7,
            y: 15,
            facing: Facing::North,
        }
    );
    assert_eq!(automap.map.wall_type(3, 4, Side::East), 5);
    assert_eq!(automap.map.wall_type(3, 4, Side::North), 0);
}

#[test]
fn finds_a_program_whose_id_is_bytes_rather_than_text() {
    // Pool of Radiance's id starts with a menu's hotkey table, not a name.
    let layout = Layout {
        id: vec![0x63, 0x14, 0x10, 0x0D, 0x0A, 0x04, 0x21, 0x9A, 0x00],
        ..layout()
    };
    let mem = FakeMemory::new();
    place_game(&mem, &layout, -0x10, &throtl_gate(), &one_wall());
    let mut reader = MapReader::new(mem, layout);

    assert_eq!(reader.read().unwrap().expect("a map").location.area, 32);
}

#[test]
fn facing_follows_the_games_eight_directions_from_north() {
    for (dir, facing) in [
        (0, Facing::North),
        (2, Facing::East),
        (4, Facing::South),
        (6, Facing::West),
        (7, Facing::NorthWest),
    ] {
        let mem = FakeMemory::new();
        let placed = Placed {
            dir,
            ..throtl_gate()
        };
        place_game(&mem, &layout(), -0x10, &placed, &one_wall());
        let mut reader = MapReader::new(mem, layout());

        assert_eq!(reader.read().unwrap().unwrap().location.facing, facing);
    }
}

#[test]
fn a_game_whose_program_is_not_in_memory_yet_has_no_map() {
    let mut reader = MapReader::new(FakeMemory::new(), layout());

    assert!(reader.read().unwrap().is_none());
}

#[test]
fn memory_that_cannot_be_read_yet_has_no_map() {
    let mem = FakeMemory::new();
    mem.unreadable.set(true);
    let mut reader = MapReader::new(mem, layout());

    assert!(reader.read().unwrap().is_none());
}

#[test]
fn a_copy_of_the_id_with_no_party_beside_it_is_passed_over() {
    let layout = layout();
    let mem = FakeMemory::new();
    // The spell name also sits in the game's spell list, far from the base.
    mem.put(0x2000, &layout.id);
    place_game(&mem, &layout, 0x3000, &throtl_gate(), &one_wall());
    let mut reader = MapReader::new(mem, layout);

    let automap = reader.read().unwrap().expect("a map");

    assert_eq!(automap.location.area, 32);
}

#[test]
fn follows_the_program_when_it_moves() {
    // Restarting the game in the same emulator loads it at another address.
    let layout = layout();
    let mem = FakeMemory::new();
    place_game(&mem, &layout, -0x10, &throtl_gate(), &one_wall());
    let mut reader = MapReader::new(mem, layout.clone());
    reader.read().unwrap().unwrap();

    let old_id = (layout.id_offset as isize - 0x10) as usize;
    reader.reader().put(old_id, &[0]);
    let moved = Placed {
        area: 34,
        ..throtl_gate()
    };
    place_game(reader.reader(), &layout, 0x200, &moved, &one_wall());

    assert_eq!(reader.read().unwrap().unwrap().location.area, 34);
}

#[test]
fn a_map_pointer_outside_conventional_memory_is_no_map() {
    // Null before the game sets it, or garbage pointing into video memory,
    // which a web API read would disturb.
    for map_at in [0, 0xA_0000, 0xA_0000 - 0x200] {
        let mem = FakeMemory::new();
        let placed = Placed {
            map_at,
            ..throtl_gate()
        };
        place_game(&mem, &layout(), -0x10, &placed, &[]);
        let mut reader = MapReader::new(mem, layout());

        assert!(reader.read().unwrap().is_none(), "map at {map_at:#x}");
    }
}

#[test]
fn an_area_with_no_walls_loaded_is_no_map() {
    // After a save loads, the map buffer stays empty until the party enters
    // an area.
    let mem = FakeMemory::new();
    place_game(&mem, &layout(), -0x10, &throtl_gate(), &[0; AREA_MAP_LEN]);
    let mut reader = MapReader::new(mem, layout());

    assert!(reader.read().unwrap().is_none());
}

#[test]
fn a_party_outside_an_area_has_no_map_though_the_last_area_stays_loaded() {
    // Mode 1 is in an area. The starting outpost, a menu town, keeps a
    // square on the grid and the last area's walls.
    for mode in [0, 2, 3, 255] {
        let mem = FakeMemory::new();
        let placed = Placed {
            mode,
            ..throtl_gate()
        };
        place_game(&mem, &layout(), -0x10, &placed, &one_wall());
        let mut reader = MapReader::new(mem, layout());

        assert!(reader.read().unwrap().is_none(), "mode {mode}");
    }
}

#[test]
fn a_game_with_no_mode_byte_reads_the_map_whatever_the_mode_would_say() {
    // Secret of the Silver Blades and the Buck Rogers games have none.
    let layout = Layout {
        mode: None,
        ..layout()
    };
    let mem = FakeMemory::new();
    let placed = Placed {
        mode: 0,
        ..throtl_gate()
    };
    place_game(&mem, &layout, -0x10, &placed, &one_wall());
    let mut reader = MapReader::new(mem, layout);

    assert_eq!(reader.read().unwrap().expect("a map").location.area, 32);
}

#[test]
fn a_game_with_no_geo_byte_reads_no_geo_number() {
    // Pools of Darkness and the later games keep none where Gold Box
    // Companion looks.
    let layout = Layout {
        geo: None,
        ..layout()
    };
    let mem = FakeMemory::new();
    place_game(&mem, &layout, -0x10, &throtl_gate(), &one_wall());
    let mut reader = MapReader::new(mem, layout);

    let location = reader.read().unwrap().expect("a map").location;

    assert_eq!((location.geo, location.area), (None, 32));
}

#[test]
fn a_position_off_the_grid_is_no_map_rather_than_a_wrong_one() {
    let mem = FakeMemory::new();
    let placed = Placed {
        x: 16,
        ..throtl_gate()
    };
    place_game(&mem, &layout(), -0x10, &placed, &one_wall());
    let mut reader = MapReader::new(mem, layout());

    assert!(reader.read().unwrap().is_none());
}

/// Builds a map from (x, y, side, wall type, door bits) entries.
fn map_with(sides: &[(u8, u8, Side, u8, u8)]) -> AreaMap {
    let mut bytes = [0u8; AREA_MAP_LEN];
    for &(x, y, side, wall, door) in sides {
        let i = y as usize * 16 + x as usize;
        match side {
            Side::North => bytes[i] |= wall << 4,
            Side::East => bytes[i] |= wall,
            Side::South => bytes[0x100 + i] |= wall << 4,
            Side::West => bytes[0x100 + i] |= wall,
        }
        let shift = match side {
            Side::North => 0,
            Side::East => 2,
            Side::South => 4,
            Side::West => 6,
        };
        bytes[0x300 + i] |= door << shift;
    }
    AreaMap::from_bytes(bytes)
}

/// Gold Box Companion's wall modes for Throtl.
fn throtl_modes() -> WallModes {
    WallModes::new([0, 3, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8]).unwrap()
}

#[test]
fn a_side_with_no_wall_type_is_open() {
    let map = map_with(&[]);

    assert_eq!(map.edge(5, 5, Side::North, &throtl_modes()), Edge::Open);
}

#[test]
fn a_wall_that_can_be_a_door_is_a_door_when_its_door_bits_are_set() {
    let map = map_with(&[
        (2, 2, Side::West, 4, 0),
        (6, 6, Side::West, 4, 1),
        (8, 8, Side::West, 4, 2),
    ]);

    assert_eq!(map.edge(2, 2, Side::West, &throtl_modes()), Edge::Wall);
    assert_eq!(map.edge(6, 6, Side::West, &throtl_modes()), Edge::Door);
    assert_eq!(map.edge(8, 8, Side::West, &throtl_modes()), Edge::Door);
}

#[test]
fn the_wall_modes_decide_what_each_wall_type_shows() {
    let modes = WallModes::new([0, 1, 2, 3, 7, 9, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8]).unwrap();
    let map = map_with(&[
        (1, 1, Side::South, 1, 0),
        (2, 1, Side::South, 2, 0),
        (3, 1, Side::South, 3, 0),
        (4, 1, Side::South, 4, 1),
        (5, 1, Side::South, 5, 0),
    ]);

    let shown: Vec<Edge> = (1..=5)
        .map(|x| map.edge(x, 1, Side::South, &modes))
        .collect();

    assert_eq!(
        shown,
        [Edge::Open, Edge::Faint, Edge::Arch, Edge::Wall, Edge::Door]
    );
}

#[test]
fn a_wall_stored_on_one_side_only_shows_from_both_sides() {
    let map = map_with(&[(3, 3, Side::East, 4, 0)]);

    assert_eq!(map.edge(4, 3, Side::West, &throtl_modes()), Edge::Wall);
}

#[test]
fn a_door_shows_only_from_the_side_whose_door_bits_are_set() {
    // Throtl square (7, 12) sees a wall to the east where square (8, 12) sees
    // a door to the west, and the game's 3D view agrees from both squares.
    let map = map_with(&[(7, 12, Side::East, 3, 0), (8, 12, Side::West, 7, 1)]);

    assert_eq!(map.edge(7, 12, Side::East, &throtl_modes()), Edge::Wall);
    assert_eq!(map.edge(8, 12, Side::West, &throtl_modes()), Edge::Door);
}

#[test]
fn a_wall_shown_from_the_far_side_is_a_door_only_by_that_sides_bits() {
    let map = map_with(&[(3, 3, Side::East, 4, 1)]);

    assert_eq!(map.edge(3, 3, Side::East, &throtl_modes()), Edge::Door);
    assert_eq!(map.edge(4, 3, Side::West, &throtl_modes()), Edge::Wall);
}

#[test]
fn only_a_wall_that_can_be_a_door_shows_through_to_the_far_side() {
    // Mode 3, an archway, belongs to the square that stores it.
    let map = map_with(&[(3, 3, Side::East, 1, 0)]);

    assert_eq!(map.edge(3, 3, Side::East, &throtl_modes()), Edge::Arch);
    assert_eq!(map.edge(4, 3, Side::West, &throtl_modes()), Edge::Open);
}

#[test]
fn without_gold_box_companions_modes_every_wall_type_is_a_wall_or_a_door() {
    let map = map_with(&[(1, 1, Side::North, 1, 0), (2, 2, Side::North, 9, 3)]);

    assert_eq!(
        map.edge(1, 1, Side::North, &WallModes::default()),
        Edge::Wall
    );
    assert_eq!(
        map.edge(2, 2, Side::North, &WallModes::default()),
        Edge::Door
    );
}

#[test]
fn an_area_with_no_walls_is_empty() {
    assert!(map_with(&[]).is_empty());
    assert!(!map_with(&[(0, 0, Side::North, 1, 0)]).is_empty());
}

/// A Game.dat in the shape Gold Box Companion writes: area records whose four
/// 2501-byte arrays are followed by sixteen int32 wall modes.
fn game_dat_with(walls: &[u8], modes: [i32; 16]) -> Vec<u8> {
    let mut file = vec![0x55u8; 0x400];
    let start = file.len();
    file.resize(start + 4 * 2501, 0);
    file[start..start + 0x100].copy_from_slice(&walls[..0x100]);
    file[start + 2501..start + 2501 + 0x100].copy_from_slice(&walls[0x100..0x200]);
    for m in modes {
        file.extend_from_slice(&m.to_le_bytes());
    }
    file.extend_from_slice(&[0xAA; 64]);
    file
}

#[test]
fn reads_the_wall_modes_of_the_area_whose_walls_match_the_live_map() {
    let map = map_with(&[(3, 4, Side::East, 1, 0), (3, 5, Side::South, 2, 0)]);
    let file = game_dat_with(
        map.bytes(),
        [0, 3, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8],
    );

    let modes = WallModes::from_game_dat(&file, &map).expect("modes");

    assert_eq!(modes, throtl_modes());
}

#[test]
fn a_game_dat_with_no_area_like_the_live_map_has_no_modes_for_it() {
    let map = map_with(&[(3, 4, Side::East, 1, 0)]);
    let other = map_with(&[(9, 9, Side::East, 1, 0)]);
    let file = game_dat_with(other.bytes(), [0; 16]);

    assert!(WallModes::from_game_dat(&file, &map).is_none());
}

#[test]
fn an_empty_map_matches_no_area_even_where_the_file_has_zeros() {
    let empty = map_with(&[]);
    let file = game_dat_with(empty.bytes(), [0; 16]);

    assert!(WallModes::from_game_dat(&file, &empty).is_none());
}

#[test]
fn a_record_with_a_mode_squire_does_not_know_is_not_trusted() {
    let map = map_with(&[(3, 4, Side::East, 1, 0)]);
    let file = game_dat_with(
        map.bytes(),
        [0, 3, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 5],
    );

    assert!(WallModes::from_game_dat(&file, &map).is_none());
    assert!(WallModes::new([5; 16]).is_none());
}
