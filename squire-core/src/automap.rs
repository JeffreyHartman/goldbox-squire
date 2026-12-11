//! Reads the area the party stands in, and where it stands, from guest memory.
//!
//! The game keeps one 16 by 16 area in four 256-byte arrays, the layout
//! Gold Box Companion reads: north and east wall types, south and west wall
//! types, an event byte, and two door bits per side. A wall type is a number
//! from 0 to 15 that picks the wall's art. What a type looks like from above
//! is not in memory. Gold Box Companion keeps a hand-made table of it per
//! area, its wall modes, in its `Game.dat`, which [`WallModes::from_game_dat`]
//! reads.

use serde::{Deserialize, Deserializer};

use crate::Error;
use crate::mem::{CONVENTIONAL_LEN, Reader};

/// The bytes of one area map: four arrays of 16 by 16.
pub const AREA_MAP_LEN: usize = 0x400;

/// The automap reads areas of 16 squares on a side.
pub const AREA_SIDE: u8 = 16;

/// The length of each of the four arrays in a `Game.dat` area record. Areas
/// up to 50 by 50 fit, and a 16 by 16 area fills the first 256 bytes.
const GAME_DAT_ARRAY_LEN: usize = 2501;

/// Where one game keeps the current area, from the game's table.
///
/// Every offset is from the program base, the address where `id` sits minus
/// `id_offset`. The base moves each time the game is loaded, and the offsets
/// do not.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Layout {
    /// Bytes the program holds at a fixed offset, written in the table as
    /// hex.
    #[serde(deserialize_with = "hex_bytes")]
    pub id: Vec<u8>,
    pub id_offset: usize,
    /// A far pointer, offset then segment, to the current area map.
    pub map_pointer: usize,
    /// Three bytes: x, y, and the facing from 0 (north) to 7, clockwise.
    pub position: usize,
    /// `None` for a game that keeps no GEO number where Gold Box Companion
    /// looks.
    pub geo: Option<usize>,
    pub area: usize,
    /// One byte, 1 while the party stands on a square of an area. Any other
    /// value is the overland map or a town the game shows only as a menu.
    /// `None` for a game with no such byte, which then shows the last area's
    /// map until the map buffer is empty.
    pub mode: Option<usize>,
    /// The party's size, 1 to 8. A copy of `id` with no party size beside it
    /// is not the program.
    pub party_size: usize,
}

impl Layout {
    pub(crate) fn validate(&self, game: &str) -> Result<(), Error> {
        if self.id.is_empty() {
            return Err(Error::Table(format!(
                "game `{game}`: the map `id` is empty"
            )));
        }
        if self.offsets().any(|o| o >= CONVENTIONAL_LEN) {
            return Err(Error::Table(format!(
                "game `{game}`: a map offset lies past conventional memory"
            )));
        }
        Ok(())
    }

    fn offsets(&self) -> impl Iterator<Item = usize> {
        [
            Some(self.id_offset),
            Some(self.map_pointer),
            Some(self.position),
            self.geo,
            Some(self.area),
            self.mode,
            Some(self.party_size),
        ]
        .into_iter()
        .flatten()
    }
}

/// Reads hex digits, two per byte.
fn hex_bytes<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
    let text = String::deserialize(d)?;
    if let Some(bad) = text.chars().find(|c| !c.is_ascii_hexdigit()) {
        return Err(serde::de::Error::custom(format!(
            "`{bad}` in the map `id` is not a hex digit"
        )));
    }
    if !text.len().is_multiple_of(2) {
        return Err(serde::de::Error::custom(
            "a hex `id` needs two digits per byte",
        ));
    }
    Ok(text
        .as_bytes()
        .chunks(2)
        .map(|pair| {
            let digits = std::str::from_utf8(pair).expect("ASCII hex digits");
            u8::from_str_radix(digits, 16).expect("two hex digits")
        })
        .collect())
}

/// Which way the party faces. The game stores 0 to 7, clockwise from north.
/// The 3D view turns in quarters, so only the four straight facings appear
/// while walking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Facing {
    North,
    NorthEast,
    East,
    SouthEast,
    South,
    SouthWest,
    West,
    NorthWest,
}

impl Facing {
    fn from_byte(b: u8) -> Option<Facing> {
        use Facing::*;
        [
            North, NorthEast, East, SouthEast, South, SouthWest, West, NorthWest,
        ]
        .get(b as usize)
        .copied()
    }

    /// Degrees clockwise from north.
    pub fn degrees(self) -> u16 {
        self as u16 * 45
    }
}

/// Where the party is: which area, which square, which way it faces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Location {
    pub geo: Option<u8>,
    pub area: u8,
    pub x: u8,
    pub y: u8,
    pub facing: Facing,
}

/// One side of a square. North is towards y = 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    North,
    East,
    South,
    West,
}

impl Side {
    pub const ALL: [Side; 4] = [Side::North, Side::East, Side::South, Side::West];

    fn opposite(self) -> Side {
        match self {
            Side::North => Side::South,
            Side::East => Side::West,
            Side::South => Side::North,
            Side::West => Side::East,
        }
    }

    fn door_shift(self) -> u8 {
        match self {
            Side::North => 0,
            Side::East => 2,
            Side::South => 4,
            Side::West => 6,
        }
    }
}

/// What one side of a square shows on the automap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    Open,
    /// A dotted line: a wall type the area draws faintly, such as a fence.
    Faint,
    Arch,
    Wall,
    Door,
}

/// What each of the 16 wall types of one area shows, in Gold Box Companion's
/// numbers: 0 and 1 nothing, 2 a dotted line, 3 an archway, 7 a wall, 8 a wall
/// that is a door when its door bits are set, 9 a door.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WallModes([u8; 16]);

impl Default for WallModes {
    /// Type 0 is nothing and every other type is a wall or a door, which is
    /// what Gold Box Companion says for most areas of Champions of Krynn.
    fn default() -> Self {
        let mut modes = [8; 16];
        modes[0] = 0;
        WallModes(modes)
    }
}

impl WallModes {
    /// `None` when a mode is not one of the numbers Squire knows.
    pub fn new(modes: [u8; 16]) -> Option<WallModes> {
        modes
            .iter()
            .all(|m| matches!(m, 0 | 1 | 2 | 3 | 7 | 8 | 9))
            .then_some(WallModes(modes))
    }

    /// The modes of the area in Gold Box Companion's `Game.dat` whose walls
    /// match `map`. `None` when no area matches, or its modes are not ones
    /// Squire knows.
    ///
    /// The match is on the wall arrays rather than on an area number, so it
    /// needs no offset into the file. Each area record holds the four arrays,
    /// 2501 bytes each, then the 16 modes as little-endian int32.
    pub fn from_game_dat(file: &[u8], map: &AreaMap) -> Option<WallModes> {
        // An empty map would match any run of zeros in the file.
        if map.is_empty() {
            return None;
        }
        let north_east = &map.bytes[..0x100];
        let south_west = &map.bytes[0x100..0x200];
        let mut from = 0;
        while let Some(found) = find(&file[from..], north_east) {
            let at = from + found;
            from = at + 1;
            let sw_at = at + GAME_DAT_ARRAY_LEN;
            let modes_at = at + 4 * GAME_DAT_ARRAY_LEN;
            if file.get(sw_at..sw_at + 0x100) != Some(south_west) {
                continue;
            }
            let raw = file.get(modes_at..modes_at + 64)?;
            let mut modes = [0u8; 16];
            for (i, m) in modes.iter_mut().enumerate() {
                let v = i32::from_le_bytes(raw[i * 4..i * 4 + 4].try_into().ok()?);
                *m = u8::try_from(v).ok()?;
            }
            return WallModes::new(modes);
        }
        None
    }

    /// Type 0 is no wall, whatever the table says for it.
    fn of(&self, wall_type: u8) -> u8 {
        if wall_type == 0 {
            0
        } else {
            self.0[wall_type as usize & 15]
        }
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// One area's map as the game keeps it in memory.
#[derive(Clone, PartialEq, Eq)]
pub struct AreaMap {
    bytes: [u8; AREA_MAP_LEN],
}

impl std::fmt::Debug for AreaMap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AreaMap").finish_non_exhaustive()
    }
}

impl AreaMap {
    pub fn from_bytes(bytes: [u8; AREA_MAP_LEN]) -> AreaMap {
        AreaMap { bytes }
    }

    pub fn bytes(&self) -> &[u8; AREA_MAP_LEN] {
        &self.bytes
    }

    /// No square has a wall on any side, as for a town the game shows only as
    /// a menu.
    pub fn is_empty(&self) -> bool {
        self.bytes[..0x200].iter().all(|&b| b == 0)
    }

    /// The wall type on one side of square (`x`, `y`), 0 for none.
    ///
    /// # Panics
    /// When `x` or `y` is 16 or more.
    pub fn wall_type(&self, x: u8, y: u8, side: Side) -> u8 {
        let i = cell(x, y);
        match side {
            Side::North => self.bytes[i] >> 4,
            Side::East => self.bytes[i] & 15,
            Side::South => self.bytes[0x100 + i] >> 4,
            Side::West => self.bytes[0x100 + i] & 15,
        }
    }

    /// The two door bits of one side of square (`x`, `y`).
    pub fn door_bits(&self, x: u8, y: u8, side: Side) -> u8 {
        (self.bytes[0x300 + cell(x, y)] >> side.door_shift()) & 3
    }

    /// What one side of square (`x`, `y`) shows from inside that square.
    ///
    /// The square across the edge stores the edge again, and the two can
    /// differ: a door can be a plain wall from the other side. A wall that can
    /// be a door (mode 8) on the far side shows on this side too, as a door
    /// only if this side's own door bits are set. Gold Box Companion draws it
    /// the same way.
    pub fn edge(&self, x: u8, y: u8, side: Side, modes: &WallModes) -> Edge {
        let mut mode = modes.of(self.wall_type(x, y, side));
        if matches!(mode, 0 | 1)
            && let Some((nx, ny)) = neighbour(x, y, side)
            && modes.of(self.wall_type(nx, ny, side.opposite())) == 8
        {
            mode = 8;
        }
        match mode {
            0 | 1 => Edge::Open,
            2 => Edge::Faint,
            3 => Edge::Arch,
            8 if self.door_bits(x, y, side) != 0 => Edge::Door,
            9 => Edge::Door,
            _ => Edge::Wall,
        }
    }
}

fn cell(x: u8, y: u8) -> usize {
    assert!(
        x < AREA_SIDE && y < AREA_SIDE,
        "square ({x}, {y}) is off the map"
    );
    y as usize * 16 + x as usize
}

fn neighbour(x: u8, y: u8, side: Side) -> Option<(u8, u8)> {
    let (nx, ny) = match side {
        Side::North => (Some(x), y.checked_sub(1)),
        Side::East => (x.checked_add(1).filter(|&v| v < AREA_SIDE), Some(y)),
        Side::South => (Some(x), y.checked_add(1).filter(|&v| v < AREA_SIDE)),
        Side::West => (x.checked_sub(1), Some(y)),
    };
    Some((nx?, ny?))
}

/// The party's area and location, read together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Automap {
    pub location: Location,
    pub map: AreaMap,
}

/// Reads the automap from a running game, through any [`Reader`].
#[derive(Debug)]
pub struct MapReader<R> {
    reader: R,
    layout: Layout,
    /// Where the program was last found. Checked again on every read,
    /// because a game restarted in the same emulator loads elsewhere.
    base: Option<isize>,
}

impl<R: Reader> MapReader<R> {
    pub fn new(reader: R, layout: Layout) -> Self {
        MapReader {
            reader,
            layout,
            base: None,
        }
    }

    pub fn reader(&self) -> &R {
        &self.reader
    }

    /// The party's area and location now. `None` while the game's program is
    /// not in memory or guest memory cannot be read yet, while the party is not
    /// in an area, as on the overland map and in a town the game shows only as
    /// a menu, while the position is off the grid, and while no area's walls
    /// are loaded.
    pub fn read(&mut self) -> Result<Option<Automap>, Error> {
        let base = match self.base {
            Some(base) if self.is_program_at(base)? => base,
            _ => match self.find_program()? {
                Some(base) => base,
                None => {
                    self.base = None;
                    return Ok(None);
                }
            },
        };
        self.base = Some(base);
        match self.read_at(base) {
            Err(Error::Unmapped { .. }) => Ok(None),
            other => other,
        }
    }

    fn read_at(&self, base: isize) -> Result<Option<Automap>, Error> {
        let l = &self.layout;
        if let Some(mode) = l.mode
            && self.byte(at(base, mode)?)? != 1
        {
            return Ok(None);
        }
        let mut position = [0u8; 3];
        self.reader.read(at(base, l.position)?, &mut position)?;
        let [x, y, dir] = position;
        let Some(facing) = Facing::from_byte(dir) else {
            return Ok(None);
        };
        if x >= AREA_SIDE || y >= AREA_SIDE {
            return Ok(None);
        }
        let geo = l.geo.map(|g| self.byte(at(base, g)?)).transpose()?;
        let area = self.byte(at(base, l.area)?)?;

        let mut far = [0u8; 4];
        self.reader.read(at(base, l.map_pointer)?, &mut far)?;
        let offset = u16::from_le_bytes([far[0], far[1]]) as usize;
        let segment = u16::from_le_bytes([far[2], far[3]]) as usize;
        let map_at = segment * 16 + offset;
        // A null pointer is a map not set yet. Video memory is never read,
        // because a web API read of it changes the emulated VGA's latches.
        if segment == 0 || map_at + AREA_MAP_LEN > CONVENTIONAL_LEN {
            return Ok(None);
        }
        let mut bytes = [0u8; AREA_MAP_LEN];
        self.reader.read(map_at, &mut bytes)?;
        let map = AreaMap::from_bytes(bytes);
        if map.is_empty() {
            return Ok(None);
        }

        Ok(Some(Automap {
            location: Location {
                geo,
                area,
                x,
                y,
                facing,
            },
            map,
        }))
    }

    fn byte(&self, addr: usize) -> Result<u8, Error> {
        let mut b = [0u8; 1];
        self.reader.read(addr, &mut b)?;
        Ok(b[0])
    }

    /// Whether the program's id and a party size sit where `base` says.
    fn is_program_at(&self, base: isize) -> Result<bool, Error> {
        let l = &self.layout;
        let mut found = vec![0u8; l.id.len()];
        let checks = (|| {
            self.reader.read(at(base, l.id_offset)?, &mut found)?;
            self.byte(at(base, l.party_size)?)
        })();
        match checks {
            Ok(size) => Ok(found == l.id && (1..=8).contains(&size)),
            Err(Error::Unmapped { .. }) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Searches conventional memory for the program's id and returns the
    /// first base with a party size beside it.
    fn find_program(&self) -> Result<Option<isize>, Error> {
        let mut guest = vec![0u8; CONVENTIONAL_LEN];
        match self.reader.read(0, &mut guest) {
            Ok(()) => {}
            Err(Error::Unmapped { .. }) => return Ok(None),
            Err(e) => return Err(e),
        }
        let mut from = 0;
        while let Some(found) = find(&guest[from..], &self.layout.id) {
            let hit = from + found;
            from = hit + 1;
            let base = hit as isize - self.layout.id_offset as isize;
            let size_at = base + self.layout.party_size as isize;
            if size_at < 0 || size_at as usize >= guest.len() {
                continue;
            }
            if (1..=8).contains(&guest[size_at as usize]) && self.fits(base) {
                return Ok(Some(base));
            }
        }
        Ok(None)
    }

    /// Whether every offset of the layout lands inside conventional memory.
    fn fits(&self, base: isize) -> bool {
        self.layout
            .offsets()
            .all(|o| (0..CONVENTIONAL_LEN as isize).contains(&(base + o as isize)))
    }
}

/// The guest address `offset` past `base`. A negative address cannot be read.
fn at(base: isize, offset: usize) -> Result<usize, Error> {
    usize::try_from(base + offset as isize).map_err(|_| Error::Unmapped { addr: 0 })
}
