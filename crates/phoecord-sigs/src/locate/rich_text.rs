//! `RichTextState`'s `TypeId`, read from the code that compares with it (macOS arm64).
//!
//! On x86-64 the type's name follows its id in memory, so the loader finds the id from the name.
//! The arm64 code builds the id from two 64-bit `mov`/`movk` constants instead, and the name
//! does not follow it. But almost every function that mentions the type's name checks an
//! `Any::type_id` result against that id (a downcast), so the pair of constants most of those
//! functions build is the type's id: this locator takes it from them.

use crate::{
    Found,
    index::{Index, Isa, Op, Step},
};

/// The type's name, as it is in the `expect` and panic messages of the downcasts.
const RICH: &[u8] = b"mana_gpui::components::rich_text::state::RichTextState";

/// How many functions must name the type for the vote to count.
const LOADERS: usize = 10;

/// How many times more functions the winner needs than the next constant.
const MARGIN: usize = 3;

/// The smallest value that is a whole 64-bit constant: one `mov` and three `movk`s have written
/// its top 16 bits. The steps of a half-built constant are smaller than that.
const WHOLE: u64 = 1 << 48;

/// What `RichTextState`'s `TypeId` is, as the 16 bytes `Any::type_id` returns: `low` first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct RichTextId {
    pub low: u64,
    pub high: u64,
}

impl RichTextId {
    /// The id as the two words `type_id` leaves in memory, little-endian.
    #[must_use]
    pub fn bytes(&self) -> [u8; 16] {
        let mut bytes = [0; 16];
        bytes[..8].copy_from_slice(&self.low.to_le_bytes());
        bytes[8..].copy_from_slice(&self.high.to_le_bytes());
        bytes
    }
}

/// The type's id on arm64: the pair of whole 64-bit constants built one after the other
/// in the functions naming the type, demanded to be [`LOADERS`] or more of them and [`MARGIN`] times the runner-up's.
pub fn rich_text_type_id(ix: &Index<'_>) -> Found<RichTextId> {
    if ix.isa != Isa::Aarch64 {
        return Err("the type id is read from arm64 code".to_owned());
    }
    let loaders = ix
        .literal(RICH)
        .into_iter()
        .map(|func| constants(&func.flat_steps()))
        .collect::<Vec<_>>();
    let (a, b) = vote(&loaders)?;
    // The compare builds the halves in whichever order it likes; `type_id` returns them in the
    // order the id sits in the image, which is where the one that matches is told.
    ordered((a, b), |bytes| !ix.text(bytes).is_empty())
}

/// `pair` as `type_id` returns it, the order of the two for which `exists` finds the 16 bytes.
fn ordered(pair: (u64, u64), exists: impl Fn(&[u8]) -> bool) -> Found<RichTextId> {
    let id = |low: u64, high: u64| RichTextId { low, high };
    let (forward, backward) = (id(pair.0, pair.1), id(pair.1, pair.0));
    match (exists(&forward.bytes()), exists(&backward.bytes())) {
        (true, false) => Ok(forward),
        (false, true) => Ok(backward),
        (false, false) => Err(format!(
            "the constants {:#x} and {:#x} are not stored together as a type id",
            pair.0, pair.1
        )),
        (true, true) => Err("the type id is stored in both orders".to_owned()),
    }
}

/// The whole 64-bit constants `steps` build, in order, each once.
fn constants(steps: &[Step]) -> Vec<u64> {
    let mut list = Vec::new();
    for step in steps {
        if let Op::Imm { value, .. } = step.op
            && value >= WHOLE
            && !list.contains(&value)
        {
            list.push(value);
        }
    }
    list
}

/// The pair of constants built one after the other that most `loaders` have, in the order they
/// are built there.
fn vote(loaders: &[Vec<u64>]) -> Found<(u64, u64)> {
    if loaders.len() < LOADERS {
        return Err(format!(
            "only {} functions name RichTextState, need {LOADERS}",
            loaders.len()
        ));
    }
    let mut counts = std::collections::BTreeMap::<(u64, u64), usize>::new();
    for list in loaders {
        let mut seen = Vec::new();
        for pair in list.windows(2) {
            let pair = (pair[0], pair[1]);
            if !seen.contains(&pair) {
                seen.push(pair);
                *counts.entry(pair).or_default() += 1;
            }
        }
    }
    let mut ranked = counts.into_iter().collect::<Vec<_>>();
    ranked.sort_by_key(|&(pair, count)| (std::cmp::Reverse(count), pair));
    let Some(&((low, high), count)) = ranked.first() else {
        return Err("no pair of 64-bit constants in the functions naming RichTextState".into());
    };
    let runner_up = ranked.get(1).map_or(0, |&(_, count)| count);
    if count < LOADERS || count < runner_up.saturating_mul(MARGIN) {
        return Err(format!(
            "no clear type id: ({low:#x}, {high:#x}) in {count} of {} functions, the next pair \
             in {runner_up}",
            loaders.len()
        ));
    }
    Ok((low, high))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::test_image::arm64;

    const LOW: u64 = 0x3e09_c2ee_ecd9_376a;
    const HIGH: u64 = 0x0984_a28b_399b_447c;

    /// `mov rd, #imm16` and `movk rd, #imm16, lsl #shift`.
    fn mov(rd: u32, value: u64, shift: u32) -> u32 {
        let part = ((value >> shift) & 0xFFFF) as u32;
        if shift == 0 {
            0xD280_0000 | part << 5 | rd
        } else {
            0xF280_0000 | (shift / 16) << 21 | part << 5 | rd
        }
    }

    fn build(rd: u32, value: u64) -> Vec<u32> {
        [0, 16, 32, 48].map(|shift| mov(rd, value, shift)).to_vec()
    }

    #[test]
    fn a_function_yields_the_whole_constants_it_builds() {
        let mut words = build(9, LOW);
        // A half-built constant, a small one and a repeat are not constants.
        words.extend([mov(10, 0x1234_5678_9abc, 0), mov(10, 0x1234_5678_9abc, 16)]);
        words.extend(build(11, HIGH));
        words.extend(build(12, LOW));
        words.push(0xD65F_03C0);
        let found = arm64(&words, |ix| {
            let func = ix.function(crate::index::test_image::BASE).unwrap();
            constants(&func.flat_steps())
        });
        assert_eq!(found, [LOW, HIGH]);
    }

    fn loaders(with: usize, noise: usize) -> Vec<Vec<u64>> {
        let mut list = vec![vec![LOW, HIGH]; with];
        list.extend((0..noise).map(|n| vec![0x7000_0000_0000_0000 + n as u64]));
        list
    }

    #[test]
    fn the_pair_most_functions_share_is_the_id_in_the_order_it_is_built() {
        assert_eq!(vote(&loaders(12, 30)).unwrap(), (LOW, HIGH));
        let mut flipped = loaders(12, 3);
        flipped.iter_mut().take(12).for_each(|l| l.reverse());
        assert_eq!(vote(&flipped).unwrap(), (HIGH, LOW));
    }

    #[test]
    fn the_order_is_the_one_the_image_stores() {
        let id = RichTextId {
            low: LOW,
            high: HIGH,
        };
        let bytes = id.bytes();
        assert_eq!(bytes[..8], LOW.to_le_bytes());
        assert_eq!(bytes[8..], HIGH.to_le_bytes());
        let stored = |image: [u8; 16]| move |want: &[u8]| want == image;
        assert_eq!(ordered((LOW, HIGH), stored(bytes)), Ok(id));
        assert_eq!(
            ordered((HIGH, LOW), stored(bytes)),
            Ok(RichTextId {
                low: LOW,
                high: HIGH
            })
        );
        assert!(ordered((HIGH, LOW), |_| false).is_err());
        assert!(ordered((HIGH, LOW), |_| true).is_err());
    }

    #[test]
    fn too_few_functions_or_no_clear_winner_is_no_id() {
        assert!(vote(&loaders(9, 0)).is_err());
        assert!(vote(&[]).is_err());
        // A runner-up with more than a third of the winners' count.
        let mut tied = loaders(12, 0);
        tied.extend(vec![vec![0x5000_0000_0000_0000, 0x5000_0000_0000_0001]; 5]);
        assert!(vote(&tied).is_err());
        // Only one constant is shared.
        assert!(vote(&vec![vec![LOW]; 20]).is_err());
        // Built in no agreed order: two pairs of equal count.
        let mut split = loaders(10, 0);
        split.iter_mut().take(5).for_each(|l| l.reverse());
        assert!(vote(&split).is_err());
    }
}
