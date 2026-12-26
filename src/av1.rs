//! Prepares AV1 pictures from the video encoder for the MP4 file.
//!
//! AV1 consists of units that carry their own length. MP4 wants them without
//! the separators between pictures, and the sequence header once more in the
//! header of the file.

const SEQUENCE: u8 = 1;
const SEPARATOR: u8 = 2;
const TILE_LIST: u8 = 8;
const PADDING: u8 = 15;

struct Unit<'a> {
    kind: u8,
    /// The first byte without the flag for a length, and the extension.
    head: &'a [u8],
    content: &'a [u8],
}

fn units(mut data: &[u8]) -> Vec<Unit<'_>> {
    let mut units = Vec::new();
    while let Some(first) = data.first() {
        let size = if first & 4 != 0 { 2 } else { 1 };
        if data.len() < size {
            break;
        }
        let (head, rest) = data.split_at(size);
        let (length, rest) = if first & 2 != 0 {
            let Some(split) = length(rest) else {
                break;
            };
            split
        } else {
            // Only the last unit may leave its length out.
            (rest.len(), rest)
        };
        let (content, rest) = rest.split_at(length.min(rest.len()));
        units.push(Unit {
            kind: first >> 3 & 15,
            head,
            content,
        });
        data = rest;
    }
    units
}

/// Reads a length of up to eight bytes with seven bits each.
fn length(data: &[u8]) -> Option<(usize, &[u8])> {
    let mut value = 0u64;
    for (index, byte) in data.iter().take(8).enumerate() {
        value |= u64::from(byte & 127) << (index * 7);
        if byte & 128 == 0 {
            return Some((value as usize, &data[index + 1..]));
        }
    }
    None
}

fn write(unit: &Unit, out: &mut Vec<u8>) {
    out.push(unit.head[0] | 2);
    out.extend_from_slice(&unit.head[1..]);
    let mut rest = unit.content.len();
    while rest > 127 {
        out.push(rest as u8 | 128);
        rest >>= 7;
    }
    out.push(rest as u8);
    out.extend_from_slice(unit.content);
}

pub fn picture(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 16);
    for unit in units(data) {
        if ![SEPARATOR, TILE_LIST, PADDING].contains(&unit.kind) {
            write(&unit, &mut out);
        }
    }
    out
}

/// The `av1C` content, if the data holds a sequence header.
pub fn header(data: &[u8]) -> Option<Vec<u8>> {
    let units = units(data);
    let unit = units.iter().find(|unit| unit.kind == SEQUENCE)?;
    let sequence = Sequence::read(unit.content)?;
    // Marker and version, profile and level, then tier and 4:2:0 with 8 bits.
    let mut out = vec![
        0x81,
        sequence.profile << 5 | sequence.level,
        sequence.tier << 7 | 0x0c,
        0,
    ];
    write(unit, &mut out);
    Some(out)
}

/// The size for encoders that only store whole blocks.
///
/// Those of AMD refuse any other width and add black lines to any other height,
/// so 1080 becomes 1082. A picture that fills the blocks has no black lines.
/// The file tells its real shape, see `Kind::Video`.
pub fn whole_blocks((width, height): (u32, u32)) -> (u32, u32) {
    (width.next_multiple_of(64), height.next_multiple_of(16))
}

struct Sequence {
    profile: u8,
    level: u8,
    tier: u8,
}

struct Bits<'a> {
    data: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    fn take(&mut self, count: usize) -> Option<u32> {
        let mut value = 0;
        for _ in 0..count {
            let byte = self.data.get(self.at / 8)?;
            value = value << 1 | u32::from(byte >> (7 - self.at % 8) & 1);
            self.at += 1;
        }
        Some(value)
    }

    fn flag(&mut self) -> Option<bool> {
        Some(self.take(1)? == 1)
    }
}

impl Sequence {
    /// Reads the beginning of a sequence header, section 5.5.1 of the
    /// AV1 specification, up to the level.
    fn read(content: &[u8]) -> Option<Self> {
        let mut bits = Bits {
            data: content,
            at: 0,
        };
        let profile = bits.take(3)? as u8;
        bits.flag()?; // a single still picture
        let level;
        let mut tier = 0;
        if bits.flag()? {
            level = bits.take(5)? as u8;
        } else {
            if bits.flag()? {
                // Two numbers for the time and a flag for equal steps.
                bits.take(32)?;
                bits.take(32)?;
                if bits.flag()? {
                    let mut zeros = 0;
                    while !bits.flag()? {
                        zeros += 1;
                    }
                    bits.take(if zeros < 32 { zeros } else { 0 })?;
                }
                if bits.flag()? {
                    // Lengths and a number for the model of the decoder.
                    bits.take(5)?;
                    bits.take(32)?;
                    bits.take(10)?;
                }
            }
            // Delay flag, number of operating points, parts of the first one.
            bits.take(1 + 5 + 12)?;
            level = bits.take(5)? as u8;
            if level > 7 {
                tier = bits.take(1)? as u8;
            }
        }
        Some(Self {
            profile,
            level,
            tier,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separators_go_and_the_sequence_moves_to_the_header() {
        // Main profile, level 13 with high tier, 1920 x 1080.
        let mut bits = String::from("000" /* profile */);
        bits += "0" /* still */;
        bits += "0" /* reduced */;
        bits += "0" /* timing */;
        bits += "0" /* display delay */;
        bits += "00000" /* one operating point */;
        bits += "000000000000";
        bits += "01101" /* level */;
        bits += "1" /* tier */;
        bits += "1010" /* 11 bits */;
        bits += "1010";
        bits += &format!("{:011b}{:011b}", 1919, 1079);
        bits += "0000000";
        let sequence: Vec<u8> = bits
            .as_bytes()
            .chunks_exact(8)
            .map(|byte| byte.iter().fold(0, |all, bit| all << 1 | (bit - b'0')))
            .collect();

        let mut data = vec![SEPARATOR << 3 | 2, 0];
        data.extend([SEQUENCE << 3 | 2, sequence.len() as u8]);
        data.extend(&sequence);
        // A frame of 200 bytes at the end, without its length.
        data.push(6 << 3);
        data.extend([7; 200]);

        let head = header(&data).unwrap();
        assert_eq!(head[..4], [0x81, 13, 0x8c, 0]);
        assert_eq!(head[4..], data[2..4 + sequence.len()]);

        let picture = picture(&data);
        let (first, last) = picture.split_at(2 + sequence.len());
        assert_eq!(first, &head[4..]);
        assert_eq!(last[..3], [6 << 3 | 2, 200 & 127 | 128, 1]);
        assert_eq!(last[3..], [7; 200]);
        assert_eq!(super::header(last), None);
    }
}
