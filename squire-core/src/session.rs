//! The public interface of the crate.
//!
//! A front end holds a `Session` and calls [`Session::party`] whenever it wants
//! fresh numbers. The session owns the anchor and hides it. Nothing above this
//! module ever learns an address or an offset.

use crate::Error;
use crate::mem::{CONVENTIONAL_LEN, Reader};
use crate::record::{self, Character};
use crate::scan;
use crate::table::Table;

/// How much of the party the session can see.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartyState {
    /// Every expected character was found and read.
    Live,
    /// Some were found. The game is probably mid-load, or the party changed.
    Partial,
    /// None were found. The game is running but no party is in memory yet.
    NotFound,
}

/// The party at one moment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Party {
    pub state: PartyState,
    /// The characters found, in the order their names were given.
    pub characters: Vec<Character>,
}

/// One character's location in the emulator's memory.
#[derive(Debug, Clone)]
struct Anchor {
    name: String,
    addr: usize,
}

/// A live view of one running game.
pub struct Session<R: Reader> {
    reader: R,
    table: Table,
    /// The names to look for, taken from the save files.
    names: Vec<String>,
    anchors: Vec<Anchor>,
}

impl<R: Reader> Session<R> {
    /// Starts a session against a reader, looking for these character names.
    ///
    /// Nothing is read until [`Session::party`] is called.
    pub fn new(reader: R, table: Table, names: Vec<String>) -> Self {
        Session {
            reader,
            table,
            names,
            anchors: Vec::new(),
        }
    }

    /// Points the session at a different party: new names, fresh search.
    ///
    /// The user picked a save slot and can choose again mid-watch. The old
    /// anchors belong to the old names, so they are dropped, and the next
    /// [`Session::party`] call scans.
    pub fn retarget(&mut self, names: Vec<String>) {
        self.names = names;
        self.anchors.clear();
    }

    pub fn reader(&self) -> &R {
        &self.reader
    }

    pub fn table(&self) -> &Table {
        &self.table
    }

    /// Reads the party as it is right now.
    ///
    /// The first call scans memory. Later calls read the addresses already
    /// found, which is why polling several times a second is cheap. Each call
    /// first checks that the name is still where it was. When it is not, the
    /// anchor is stale and the session scans again rather than reporting old
    /// numbers as if they were live.
    pub fn party(&mut self) -> Result<Party, Error> {
        // No names yet: the game was launched before its first save exists.
        // There is nothing to look for, and a scan would read guest memory
        // for nothing on every poll.
        if self.names.is_empty() {
            return Ok(Party {
                state: PartyState::NotFound,
                characters: Vec::new(),
            });
        }
        let mut scanned = false;
        if !self.anchors_still_valid()? {
            self.anchors = self.scan_for_party()?;
            scanned = true;
        }
        let mut characters = self.read_anchored()?;
        // A name with no valid record is a stale anchor whose name survived, a
        // record caught mid-write, or a party caught mid-load. Each one needs a
        // fresh search, at most one per poll.
        if characters.len() < self.names.len() && !scanned {
            self.anchors = self.scan_for_party()?;
            characters = self.read_anchored()?;
        }

        let state = if characters.is_empty() {
            PartyState::NotFound
        } else if characters.len() == self.names.len() {
            PartyState::Live
        } else {
            PartyState::Partial
        };

        Ok(Party { state, characters })
    }

    /// Checks that each anchor still points at the character it named.
    ///
    /// This reads sixteen bytes per character, so it costs far less than a
    /// scan. A level up, a wound or a spell all leave the name untouched, which
    /// is why the name is the anchor. Loading a save or restarting the emulator
    /// moves the record, and this is what notices.
    fn anchors_still_valid(&self) -> Result<bool, Error> {
        if self.anchors.is_empty() {
            return Ok(false);
        }
        let field = self
            .table
            .field("name")
            .ok_or_else(|| Error::Table("the table has no field `name`".into()))?;

        for anchor in &self.anchors {
            // The needle is the name as the record stores it, prefix or
            // terminator included, so this check is exact for both shapes.
            let Some(needle) = crate::record::name_needle(field, &anchor.name) else {
                return Ok(false);
            };
            let mut buf = vec![0u8; needle.len()];
            match self.reader.read(anchor.addr + field.offset, &mut buf) {
                Ok(_) => {}
                // The address went away. That is staleness, not a failure.
                Err(Error::Unmapped { .. }) => return Ok(false),
                Err(e) => return Err(e),
            }
            if buf != needle {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Reads and decodes the record at each anchor, skipping any that cannot
    /// be read or no longer validate.
    fn read_anchored(&self) -> Result<Vec<Character>, Error> {
        let mut characters = Vec::new();
        for anchor in &self.anchors {
            let mut buf = vec![0u8; self.table.record_len];
            match self.reader.read(anchor.addr, &mut buf) {
                Ok(()) => {}
                Err(Error::Unmapped { .. }) => continue,
                Err(e) => return Err(e),
            }
            if record::validate(&self.table, &buf).is_ok() {
                characters.push(record::decode(&self.table, &buf)?);
            }
        }
        Ok(characters)
    }

    /// Searches conventional memory for every named character. Video memory
    /// is left alone, because a read of it through the web API changes the
    /// emulated VGA's latches.
    fn scan_for_party(&self) -> Result<Vec<Anchor>, Error> {
        let mut guest = vec![0u8; CONVENTIONAL_LEN];
        match self.reader.read(0, &mut guest) {
            Ok(()) => {}
            // The emulator has not set up the machine yet.
            Err(Error::Unmapped { .. }) => return Ok(Vec::new()),
            Err(e) => return Err(e),
        }

        let mut anchors: Vec<Anchor> = Vec::new();
        for hit in scan::find_records(&self.table, &guest, &self.names) {
            // The first copy of a name wins. A second copy is usually the
            // save file still sitting in a DOS buffer.
            if anchors.iter().any(|a| a.name == hit.name) {
                continue;
            }
            anchors.push(Anchor {
                name: hit.name,
                addr: hit.offset,
            });
        }

        // Report characters in the order the caller named them, which is the
        // party's marching order, not the order they happen to sit in memory.
        anchors.sort_by_key(|a| {
            self.names
                .iter()
                .position(|n| *n == a.name)
                .unwrap_or(usize::MAX)
        });
        Ok(anchors)
    }
}
