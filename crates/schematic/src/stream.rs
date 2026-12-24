//! Reads a schematic one layer of blocks at a time, for builds too big to hold as a clipboard.
//!
//! [`crate::load_schematic`] keeps the block array three times over while it reads (3.6 bytes
//! per block of volume, air included). Here the file is read twice: [`read_header`] takes
//! everything but the blocks (the tags of a compound come in any order, so the palette may
//! stand after them), [`read_layers`] hands the blocks on, one `y` after the other.

use anyhow::{bail, ensure, Context, Result};
use flate2::read::GzDecoder;
use mchprs_blocks::block_entities::BlockEntity;
use mchprs_blocks::BlockPos;
use nbt::Value;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;

/// Everything about a schematic but its blocks. Positions count from its minimum corner.
#[derive(Debug, Default)]
pub struct Header {
    pub size_x: u32,
    pub size_y: u32,
    pub size_z: u32,
    /// The block state id of each palette index of the file.
    pub palette: Vec<u32>,
    pub block_entities: Vec<(BlockPos, BlockEntity)>,
}

/// Called with `y` and the palette indices of that layer, by `z * size_x + x`.
type LayerFn<'a> = &'a mut dyn FnMut(u32, &[u16]) -> Result<()>;

pub fn read_header(path: &Path) -> Result<Header> {
    let mut header = Header::default();
    let mut version = 0;
    Tags::open(path)?.root(&mut header, &mut version, None)?;
    ensure!((2..=3).contains(&version), "unknown schematic version: {version}");
    ensure!(!header.palette.is_empty(), "the schematic has no palette");
    Ok(header)
}

pub fn read_layers(
    path: &Path,
    header: &Header,
    mut layer: impl FnMut(u32, &[u16]) -> Result<()>,
) -> Result<()> {
    let mut again = Header {
        size_x: header.size_x,
        size_y: header.size_y,
        size_z: header.size_z,
        ..Default::default()
    };
    Tags::open(path)?.root(&mut again, &mut 0, Some(&mut layer))
}

struct Tags {
    src: BufReader<GzDecoder<BufReader<File>>>,
}

impl Tags {
    fn open(path: &Path) -> Result<Tags> {
        let file = File::open(path).with_context(|| path.display().to_string())?;
        Ok(Tags {
            src: BufReader::with_capacity(1 << 16, GzDecoder::new(BufReader::new(file))),
        })
    }

    fn bytes<const N: usize>(&mut self) -> Result<[u8; N]> {
        let mut b = [0; N];
        self.src.read_exact(&mut b)?;
        Ok(b)
    }

    fn name(&mut self) -> Result<String> {
        let len = u16::from_be_bytes(self.bytes()?);
        let mut name = vec![0; len as usize];
        self.src.read_exact(&mut name)?;
        Ok(String::from_utf8(name)?)
    }

    fn root(&mut self, header: &mut Header, version: &mut i32, layers: Option<LayerFn>) -> Result<()> {
        ensure!(self.bytes::<1>()? == [10], "not a schematic: no compound at the root");
        self.name()?;
        self.compound(header, version, layers)
    }

    /// The entries of a compound that is the schematic, or holds it (`Schematic`), or its
    /// blocks (`Blocks`, version 3).
    fn compound(
        &mut self,
        header: &mut Header,
        version: &mut i32,
        mut layers: Option<LayerFn>,
    ) -> Result<()> {
        loop {
            let [id] = self.bytes()?;
            if id == 0 {
                return Ok(());
            }
            let name = self.name()?;
            match (name.as_str(), id) {
                ("Schematic" | "Blocks", 10) => {
                    // a closure cannot be lent on through an `Option` in a loop without this
                    let inner = layers.as_mut().map(|f| &mut **f as LayerFn);
                    self.compound(header, version, inner)?;
                }
                ("BlockData" | "Data", 7) => {
                    let len = i32::from_be_bytes(self.bytes()?) as u32 as u64;
                    match &mut layers {
                        Some(layer) => return self.blocks(header, len, layer),
                        None => {
                            let read = io::copy(&mut (&mut self.src).take(len), &mut io::sink())?;
                            ensure!(read == len, "the schematic ends in its blocks");
                        }
                    }
                }
                ("BlockEntities", 9) => {
                    let [of] = self.bytes()?;
                    let len = i32::from_be_bytes(self.bytes()?);
                    for _ in 0..len {
                        let value = Value::from_reader(of, &mut self.src)?;
                        if layers.is_none() {
                            header.block_entities.extend(block_entity(&value)?);
                        }
                    }
                }
                _ => {
                    let value = Value::from_reader(id, &mut self.src)?;
                    if layers.is_some() && name != "Version" {
                        continue;
                    }
                    match (name.as_str(), value) {
                        ("Width", Value::Short(n)) => header.size_x = n as u16 as u32,
                        ("Height", Value::Short(n)) => header.size_y = n as u16 as u32,
                        ("Length", Value::Short(n)) => header.size_z = n as u16 as u32,
                        ("Version", Value::Int(n)) => *version = n,
                        ("Palette", Value::Compound(entries)) => {
                            for (block, index) in &entries {
                                let Value::Int(index) = index else {
                                    bail!("palette entry {block} has no number");
                                };
                                let index = *index as usize;
                                ensure!(index < 1 << 16, "palette index {index}");
                                if header.palette.len() <= index {
                                    header.palette.resize(index + 1, 0);
                                }
                                header.palette[index] = crate::parse_block(block)
                                    .with_context(|| format!("error parsing block: {block}"))?
                                    .get_id();
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    /// The block array: a varint per block, by y, z and x.
    fn blocks(&mut self, header: &Header, mut len: u64, layer: LayerFn) -> Result<()> {
        let area = header.size_x as usize * header.size_z as usize;
        ensure!(area > 0, "the schematic has no size");
        let mut cells = vec![0u16; area];
        let (mut y, mut at) = (0, 0);
        let (mut value, mut shift) = (0u32, 0);
        while len > 0 {
            let buffer = self.src.fill_buf()?;
            ensure!(!buffer.is_empty(), "the schematic ends in its blocks");
            let used = buffer.len().min(len as usize);
            for &b in &buffer[..used] {
                value |= ((b & 127) as u32) << shift;
                if b & 128 != 0 {
                    shift += 7;
                    ensure!(shift < 32, "a block's palette index is too long");
                    continue;
                }
                ensure!(value < 1 << 16, "palette index {value}");
                cells[at] = value as u16;
                (value, shift) = (0, 0);
                at += 1;
                if at == area {
                    ensure!(y < header.size_y, "the schematic has more blocks than its size");
                    layer(y, &cells)?;
                    (y, at) = (y + 1, 0);
                }
            }
            self.src.consume(used);
            len -= used as u64;
        }
        ensure!(
            y == header.size_y && at == 0,
            "the schematic has fewer blocks than its size"
        );
        Ok(())
    }
}

/// As `load_schematic` reads it: version 3 keeps the entity's own tags in `Data`.
fn block_entity(value: &Value) -> Result<Option<(BlockPos, BlockEntity)>> {
    let Value::Compound(entity) = value else {
        bail!("a block entity is not a compound");
    };
    let Some(Value::IntArray(pos)) = entity.get("Pos") else {
        bail!("a block entity has no position");
    };
    ensure!(pos.len() == 3, "a block entity has no position");
    let Some(Value::String(id)) = entity.get("Id").or(entity.get("id")) else {
        bail!("a block entity has no id");
    };
    let data = match entity.get("Data") {
        Some(Value::Compound(data)) => data,
        _ => entity,
    };
    Ok(BlockEntity::from_nbt(id, data).map(|e| (BlockPos::new(pos[0], pos[1], pos[2]), e)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{create_clipboard, load_schematic, save_schematic};
    use mchprs_blocks::blocks::{Block, Comparator, RedstoneWire};
    use mchprs_world::testing::TestWorld;
    use mchprs_world::World;

    /// The layers and block entities are the ones `load_schematic` finds.
    #[test]
    fn layers_equal_the_clipboard() {
        let mut world = TestWorld::new(2, 1, 2);
        // more than 128 states: palette indices of two bytes
        let mut n = 0u32;
        for x in 2..21 {
            for y in 1..6 {
                for z in 3..20 {
                    n = n.wrapping_mul(1664525).wrapping_add(1013904223);
                    let pos = BlockPos::new(x, y, z);
                    match n >> 24 {
                        k if k < 180 => {
                            let mut wire = RedstoneWire::default();
                            wire.power = (n >> 8 & 15) as u8;
                            if n >> 12 & 1 == 1 {
                                wire.north = mchprs_blocks::blocks::RedstoneWireSide::Up;
                            }
                            if n >> 13 & 7 > 1 {
                                wire.east = mchprs_blocks::blocks::RedstoneWireSide::Side;
                            }
                            if n >> 16 & 3 > 1 {
                                wire.west = mchprs_blocks::blocks::RedstoneWireSide::Side;
                            }
                            world.set_block(pos, Block::RedstoneWire(wire));
                        }
                        k if k < 200 => {
                            world.set_block(pos, Block::Comparator(Comparator::default()));
                            let output_strength = (n >> 8 & 15) as u8;
                            world.set_block_entity(pos, BlockEntity::Comparator { output_strength });
                        }
                        _ => {}
                    }
                }
            }
        }
        let corner = BlockPos::new(2, 1, 3);
        let clip = create_clipboard(&mut world, corner, corner, BlockPos::new(20, 5, 19));
        let path = std::env::temp_dir().join(format!("mchprs-stream-{}.schem", std::process::id()));
        save_schematic(&path, &clip).unwrap();
        let clip = load_schematic(&path).unwrap();
        let header = read_header(&path).unwrap();
        assert_eq!((header.size_x, header.size_y, header.size_z), (19, 5, 17));
        assert!(header.palette.len() > 128, "{}", header.palette.len());
        let mut all = Vec::new();
        read_layers(&path, &header, |y, cells| {
            assert_eq!(all.len(), y as usize * 19 * 17);
            all.extend(cells.iter().map(|&c| header.palette[c as usize]));
            Ok(())
        })
        .unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(all.len(), clip.data.entries());
        for (i, id) in all.into_iter().enumerate() {
            assert_eq!(id, clip.data.get_entry(i), "block {i}");
        }
        assert_eq!(header.block_entities.len(), clip.block_entities.len());
        assert!(!header.block_entities.is_empty());
        for (pos, entity) in &header.block_entities {
            let clip = clip.block_entities.get(pos);
            assert_eq!(format!("{clip:?}"), format!("{:?}", Some(entity)));
        }
    }
}
