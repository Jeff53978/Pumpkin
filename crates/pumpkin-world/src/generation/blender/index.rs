//! The set of old chunks of one dimension, together with their blending data.
//!
//! Vanilla keeps `blending_data` on every old chunk and computes it while the
//! neighbourhood is loaded. Here it is computed once, for the chunks that exist when
//! the index is built, and stored next to the region folder. Generation then never
//! depends on which chunks happen to be loaded or in which order they are generated.

use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::Arc;

use bytes::{Buf, BufMut};
use pumpkin_data::chunk::{Biome, ChunkStatus};
use pumpkin_util::math::vector2::Vector2;
use rustc_hash::{FxHashMap, FxHashSet};

use super::blending_data::{BlendingData, COLUMN_COUNT, side};
use crate::chunk::format::anvil::{AnvilRegion, CHUNK_COUNT, REGION_SIZE};
use crate::chunk::format::linear::LinearV2File;
use crate::chunk::format::pump::PumpFile;
use crate::chunk::io::RegionFile;
use crate::chunk::io::converter::{RegionFormat, parse_region_file_name};
use crate::chunk::{ChunkData, ChunkReadingError};

/// File name of the index inside a dimension folder.
pub const INDEX_FILE_NAME: &str = "blending.dat";
const MAGIC: [u8; 8] = *b"PBLEND\x00\x01";

#[derive(Default, Debug)]
pub struct BlendingIndex {
    chunks: FxHashMap<(i32, i32), Arc<BlendingData>>,
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn read_region<R: RegionFile>(
    path: &Path,
    region: Vector2<i32>,
    visit: &mut impl FnMut(ChunkData),
) -> Result<(), ChunkReadingError> {
    let file = R::open(path, region)?;
    for index in 0..CHUNK_COUNT {
        let Some(raw) = file.read_chunk(index)? else {
            continue;
        };
        let position = Vector2::new(
            region.x * REGION_SIZE as i32 + (index % REGION_SIZE) as i32,
            region.y * REGION_SIZE as i32 + (index / REGION_SIZE) as i32,
        );
        let bytes = R::decode_chunk(raw)?;
        let chunk = ChunkData::internal_from_bytes(&bytes, position)
            .map_err(ChunkReadingError::ParsingError)?;
        visit(chunk);
    }
    Ok(())
}

fn for_each_chunk(region_folder: &Path, mut visit: impl FnMut(ChunkData)) -> io::Result<()> {
    for entry in std::fs::read_dir(region_folder)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some((region, format)) = name.to_str().and_then(parse_region_file_name) else {
            continue;
        };
        let path = entry.path();
        match format {
            RegionFormat::Anvil => read_region::<AnvilRegion>(&path, region, &mut visit),
            RegionFormat::Linear => read_region::<LinearV2File>(&path, region, &mut visit),
            RegionFormat::Pump => read_region::<PumpFile>(&path, region, &mut visit),
        }
        .map_err(|error| invalid(format!("{}: {error}", path.display())))?;
    }
    Ok(())
}

impl BlendingIndex {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.chunks.is_empty()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.chunks.len()
    }

    #[must_use]
    pub fn get(&self, chunk_x: i32, chunk_z: i32) -> Option<&Arc<BlendingData>> {
        self.chunks.get(&(chunk_x, chunk_z))
    }

    /// Positions of every old chunk.
    pub fn positions(&self) -> impl Iterator<Item = (i32, i32)> + '_ {
        self.chunks.keys().copied()
    }

    pub fn insert(&mut self, chunk_x: i32, chunk_z: i32, data: BlendingData) {
        self.chunks.insert((chunk_x, chunk_z), Arc::new(data));
    }

    /// Treats every fully generated chunk in `region_folder` as old terrain.
    pub fn build(region_folder: &Path, min_section: i32, max_section: i32) -> io::Result<Self> {
        let mut old = FxHashSet::default();
        for_each_chunk(region_folder, |chunk| {
            if chunk.status == ChunkStatus::Full {
                old.insert((chunk.x, chunk.z));
            }
        })?;

        let mut index = Self::default();
        for_each_chunk(region_folder, |chunk| {
            if chunk.status != ChunkStatus::Full {
                return;
            }
            let mut new_sides = 0;
            for (bit, step_x, step_z) in side::ALL {
                if !old.contains(&(chunk.x + step_x, chunk.z + step_z)) {
                    new_sides |= bit;
                }
            }
            let data = BlendingData::from_chunk(&chunk, min_section, max_section, new_sides);
            index.insert(chunk.x, chunk.z, data);
        })?;
        Ok(index)
    }

    /// Loads the index of a dimension; `Ok(None)` when the dimension has none.
    pub fn load(dim_folder: &Path) -> io::Result<Option<Self>> {
        let file = match std::fs::File::open(dim_folder.join(INDEX_FILE_NAME)) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let mut bytes = Vec::new();
        flate2::read::GzDecoder::new(file).read_to_end(&mut bytes)?;
        Self::decode(&bytes).map(Some)
    }

    pub fn save(&self, dim_folder: &Path) -> io::Result<()> {
        let target = dim_folder.join(INDEX_FILE_NAME);
        let temporary = target.with_extension("tmp");
        let mut encoder = flate2::write::GzEncoder::new(
            std::fs::File::create(&temporary)?,
            flate2::Compression::default(),
        );
        encoder.write_all(&self.encode())?;
        encoder.finish()?.sync_all()?;
        std::fs::rename(temporary, target)
    }

    fn encode(&self) -> Vec<u8> {
        let mut biome_names: Vec<&str> = Vec::new();
        let mut name_index = FxHashMap::default();
        for data in self.chunks.values() {
            for &id in data
                .biomes
                .iter()
                .flatten()
                .flat_map(|column| column.iter())
            {
                name_index.entry(id).or_insert_with(|| {
                    biome_names
                        .push(Biome::from_id(id).map_or("plains", |biome| biome.registry_id));
                    (biome_names.len() - 1) as u8
                });
            }
        }

        let mut out = Vec::new();
        out.put_slice(&MAGIC);
        out.put_u16(biome_names.len() as u16);
        for name in &biome_names {
            out.put_u16(name.len() as u16);
            out.put_slice(name.as_bytes());
        }

        let mut positions: Vec<_> = self.chunks.keys().copied().collect();
        positions.sort_unstable();
        out.put_u32(positions.len() as u32);
        for (x, z) in positions {
            let data = &self.chunks[&(x, z)];
            out.put_i32(x);
            out.put_i32(z);
            out.put_i32(data.min_section);
            out.put_i32(data.max_section);
            for column in 0..COLUMN_COUNT {
                out.put_f32(data.heights[column]);
                let densities = data.densities[column].as_deref().unwrap_or(&[]);
                out.put_u16(densities.len() as u16);
                for &density in densities {
                    out.put_f32(density);
                }
                let biomes = data.biomes[column].as_deref().unwrap_or(&[]);
                out.put_u16(biomes.len() as u16);
                for id in biomes {
                    out.put_u8(name_index[id]);
                }
            }
        }
        out
    }

    fn decode(mut input: &[u8]) -> io::Result<Self> {
        fn need(input: &[u8], bytes: usize) -> io::Result<()> {
            if input.remaining() < bytes {
                Err(invalid("truncated blending index"))
            } else {
                Ok(())
            }
        }

        need(input, MAGIC.len() + 2)?;
        if input[..MAGIC.len()] != MAGIC {
            return Err(invalid("not a blending index"));
        }
        input.advance(MAGIC.len());

        let name_count = input.get_u16();
        let mut biome_ids = Vec::with_capacity(usize::from(name_count));
        for _ in 0..name_count {
            need(input, 2)?;
            let length = usize::from(input.get_u16());
            need(input, length)?;
            let name = std::str::from_utf8(&input[..length]).map_err(|e| invalid(e.to_string()))?;
            let biome =
                Biome::from_name(name).ok_or_else(|| invalid(format!("unknown biome {name}")))?;
            biome_ids.push(biome.id);
            input.advance(length);
        }

        need(input, 4)?;
        let count = input.get_u32();
        let mut index = Self::default();
        for _ in 0..count {
            need(input, 16)?;
            let (x, z) = (input.get_i32(), input.get_i32());
            let mut data = BlendingData::empty(input.get_i32(), input.get_i32());
            for column in 0..COLUMN_COUNT {
                need(input, 6)?;
                data.heights[column] = input.get_f32();
                let length = usize::from(input.get_u16());
                need(input, length * 4 + 2)?;
                if length > 0 {
                    data.densities[column] = Some((0..length).map(|_| input.get_f32()).collect());
                }
                let length = usize::from(input.get_u16());
                need(input, length)?;
                if length > 0 {
                    let biomes = input[..length]
                        .iter()
                        .map(|&i| biome_ids.get(usize::from(i)).copied())
                        .collect::<Option<_>>()
                        .ok_or_else(|| invalid("biome index out of range"))?;
                    data.biomes[column] = Some(biomes);
                    input.advance(length);
                }
            }
            index.insert(x, z, data);
        }
        Ok(index)
    }
}
