//! Prepares pictures from the video encoder for the MP4 file.
//!
//! H.264 and HEVC separate their units with start codes. MP4 wants the length in
//! front of every unit and the parameter sets once in the header.

use serde::{Deserialize, Serialize};

use crate::av1;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Codec {
    /// Plays everywhere.
    #[default]
    H264,
    /// Smaller files, but not every player can open them.
    Hevc,
    /// The smallest files, but only newer devices can play them.
    Av1,
}

#[derive(PartialEq, Eq)]
enum Unit {
    /// Parameter sets in the order in which the header lists them.
    Set(usize),
    Delimiter,
    Picture,
}

impl Codec {
    fn unit(self, unit: &[u8]) -> Unit {
        match self {
            Self::H264 => match unit[0] & 31 {
                7 => Unit::Set(0),
                8 => Unit::Set(1),
                9 => Unit::Delimiter,
                _ => Unit::Picture,
            },
            Self::Hevc => match unit[0] >> 1 & 63 {
                32 => Unit::Set(0),
                33 => Unit::Set(1),
                34 => Unit::Set(2),
                35 => Unit::Delimiter,
                _ => Unit::Picture,
            },
            // Has units of another kind, see `av1`.
            Self::Av1 => Unit::Picture,
        }
    }
}

/// Splits the data of the encoder at its start codes.
fn units(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut at = 0;
    while at + 3 <= data.len() {
        // The third byte decides how far the search may jump.
        match data[at + 2] {
            0 => at += 1,
            1 if data[at] == 0 && data[at + 1] == 0 => {
                starts.push(at + 3);
                at += 3;
            }
            _ => at += 3,
        }
    }
    let ends = starts.iter().skip(1).map(|start| start - 3);
    let ends = ends.chain([data.len()]);
    starts
        .iter()
        .zip(ends)
        .map(|(start, end)| {
            let unit = &data[*start..end];
            let zeros = unit.iter().rev().take_while(|byte| **byte == 0).count();
            &unit[..unit.len() - zeros]
        })
        .filter(|unit| !unit.is_empty())
        .collect()
}

/// The picture with lengths instead of start codes, without parameter sets.
pub fn picture(codec: Codec, data: &[u8]) -> Vec<u8> {
    if codec == Codec::Av1 {
        return av1::picture(data);
    }
    let mut out = Vec::with_capacity(data.len() + 16);
    for unit in units(data) {
        if codec.unit(unit) == Unit::Picture {
            out.extend_from_slice(&(unit.len() as u32).to_be_bytes());
            out.extend_from_slice(unit);
        }
    }
    out
}

/// The `avcC`, `hvcC` or `av1C` content, if the data holds all parameter sets.
pub fn header(codec: Codec, data: &[u8]) -> Option<Vec<u8>> {
    let mut sets: [Vec<&[u8]>; 3] = Default::default();
    for unit in units(data) {
        if let Unit::Set(kind) = codec.unit(unit)
            && !sets[kind].contains(&unit)
        {
            sets[kind].push(unit);
        }
    }
    let mut out = Vec::new();
    let list = |out: &mut Vec<u8>, sets: &[&[u8]]| {
        for set in sets {
            out.extend_from_slice(&(set.len() as u16).to_be_bytes());
            out.extend_from_slice(set);
        }
    };
    match codec {
        Codec::Av1 => return av1::header(data),
        Codec::H264 => {
            let first = sets[0].first().filter(|set| set.len() >= 4)?;
            let pictures = &sets[1];
            if pictures.is_empty() {
                return None;
            }
            // Version, profile, compatibility, level, four length bytes.
            out.extend_from_slice(&[1, first[1], first[2], first[3], 0xff]);
            out.push(0xe0 | sets[0].len() as u8);
            list(&mut out, &sets[0]);
            out.push(pictures.len() as u8);
            list(&mut out, pictures);
            if matches!(first[1], 100 | 110 | 122 | 144) {
                // 4:2:0 with 8 bits, no extension sets.
                out.extend_from_slice(&[0xfd, 0xf8, 0xf8, 0]);
            }
        }
        Codec::Hevc => {
            if sets.iter().any(Vec::is_empty) {
                return None;
            }
            // Behind the unit header and one byte with layers and nesting
            // follow twelve bytes with profile, compatibility and level.
            let plain = unescape(sets[1][0]);
            let layers = *plain.get(2)?;
            out.push(1);
            out.extend_from_slice(plain.get(3..15)?);
            // No segmentation, unknown parallelism, 4:2:0 with 8 bits.
            out.extend_from_slice(&[0xf0, 0, 0xfc, 0xfd, 0xf8, 0xf8, 0, 0]);
            let (count, nested) = ((layers >> 1 & 7) + 1, layers & 1);
            out.push(count << 3 | nested << 2 | 3);
            out.push(3);
            for (kind, sets) in [32u8, 33, 34].into_iter().zip(&sets) {
                out.push(0x80 | kind);
                out.extend_from_slice(&(sets.len() as u16).to_be_bytes());
                list(&mut out, sets);
            }
        }
    }
    Some(out)
}

/// Removes the bytes that keep start codes out of a unit.
fn unescape(unit: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(unit.len());
    let mut zeros = 0;
    for byte in unit {
        if zeros >= 2 && *byte == 3 {
            zeros = 0;
            continue;
        }
        zeros = if *byte == 0 { zeros + 1 } else { 0 };
        out.push(*byte);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units_get_lengths_and_the_sets_move_to_the_header() {
        let data = [
            0, 0, 0, 1, 9, 16, // delimiter
            0, 0, 0, 1, 0x67, 100, 0, 52, 7, // sequence
            0, 0, 0, 1, 0x68, 5, 6, // picture set
            0, 0, 1, 0x65, 1, 0, 0, 3, 1, 9, // picture with an escape byte
            0, 0, 1, 0x65, 2, 8,
        ];
        assert_eq!(
            picture(Codec::H264, &data),
            [0, 0, 0, 7, 0x65, 1, 0, 0, 3, 1, 9, 0, 0, 0, 3, 0x65, 2, 8]
        );
        assert_eq!(
            header(Codec::H264, &data).unwrap(),
            [
                1, 100, 0, 52, 0xff, 0xe1, 0, 5, 0x67, 100, 0, 52, 7, 1, 0, 3, 0x68, 5, 6, 0xfd,
                0xf8, 0xf8, 0
            ]
        );
        assert_eq!(header(Codec::H264, &data[..15]), None);
    }
}
