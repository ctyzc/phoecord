//! The playback speed controls on macOS arm64, read on Stable 2.0.102170 and Canary 2.0.102275.
//! The functions are the ones of x86-64; what differs is where the numbers are. A speed or a width
//! is a constant in the instruction (`fmov s0, #0.5`, `mov w8, #0x43920000`), so another one is
//! another instruction of the same form, and only the lists are data.

use super::{
    ENDS_AFTER, FASTEST, NATIVE_VIDEO, NATIVE_VOICE, NATIVE_WIDTH, SLOWEST, VIDEO, VOICE, WIDTH,
    bytes_of, put,
};
use crate::{
    Found,
    arm64::{Insn, adrp, decode_all},
    index::{Func, Index},
    locate::CodePatch,
    pattern::Pattern,
};

/// `snap`, whole: `fmov s0, #0.5`, the list's `adrp; add`, and the loop up to its return.
const SNAP: Pattern = Pattern::new(
    "01 1C A0 4E 00 10 2C 1E 88 00 80 52 ?? ?? ?? ?? 29 ?? ?? 91 22 69 68 BC 03 38 21 1E \
     6A 00 26 1E 4A 79 00 12 43 38 21 1E 6B 00 26 1E 6B 79 00 12 5F 01 0B 6B 40 8C 20 1E \
     08 11 00 91 1F 71 00 F1 A1 FE FF 54 C0 03 5F D6",
);
/// Where [`SNAP`] has its first speed and its list.
const SNAP_FIRST: usize = 0x04;
const SNAP_LIST: usize = 0x0C;
const SNAP_LEN: usize = 0x48;

/// `allowed` and, right after it, `next`.
const VOICE_PAIR: Pattern = Pattern::new(
    "09 00 80 D2 ?? ?? ?? ?? 01 ?? ?? BD ?? ?? ?? ?? 08 ?? ?? 91 02 69 69 BC 42 D4 A0 7E \
     40 20 21 1E 24 59 4C FA 29 11 00 91 61 FF FF 54 40 20 21 1E E0 57 9F 1A C0 03 5F D6 \
     08 00 80 D2 0A 02 80 52 ?? ?? ?? ?? 21 ?? ?? BD ?? ?? ?? ?? 29 ?? ?? 91 22 79 68 BC \
     42 D4 A0 7E 40 20 21 1E C4 00 00 54 08 05 00 91 4A 11 00 F1 41 FF FF 54 00 10 2D 1E \
     C0 03 5F D6 08 05 00 11 08 05 40 92 20 79 68 BC C0 03 5F D6",
);
/// `allowed`'s `adrp; add` of the list, its length, and in `next` the list's size in bytes
/// (`mov w10, #0x10`), its `adrp; add` and the mask it goes round with (`and x8, x8, #3`).
const ALLOWED_LIST: usize = 0x0C;
const ALLOWED_LEN: usize = 0x38;
const NEXT_SIZE: usize = ALLOWED_LEN + 0x04;
const NEXT_LIST: usize = ALLOWED_LEN + 0x10;
const NEXT_MASK: usize = ALLOWED_LEN + 0x40;
/// The length of [`range_check`].
const CHECK_LEN: usize = 24;

/// The 8-bit form of `value` in an `fmov`, if it has one.
fn fmov_imm(value: f32) -> Option<u32> {
    let bits = value.to_bits();
    let (sign, exp, frac) = (bits >> 31, (bits >> 23) & 0xFF, bits & 0x7F_FFFF);
    // The exponent is `NOT(b) b b b b b c d`.
    let b = (exp >> 6) & 1;
    let whole = exp >> 7 != b && (exp >> 2) & 0x1F == b * 0x1F && frac.trailing_zeros() >= 19;
    whole.then_some(sign << 7 | b << 6 | (exp & 3) << 4 | frac >> 19)
}

/// `fmov s<rd>, #value`.
fn fmov(rd: u32, value: f32) -> Found<u32> {
    fmov_imm(value)
        .map(|imm| 0x1E20_1000 | imm << 13 | rd)
        .ok_or_else(|| format!("{value} is no fmov constant"))
}

/// `mov w<rd>, #value`, a float whose low half is zero.
fn mov_float(rd: u32, value: f32) -> Found<u32> {
    let bits = value.to_bits();
    (bits & 0xFFFF == 0)
        .then_some(0x52A0_0000 | (bits >> 16) << 5 | rd)
        .ok_or_else(|| format!("{value} does not fit one mov"))
}

fn words(ix: &Index<'_>, func: &Func<'_>) -> Vec<(usize, u32)> {
    ix.image
        .read(func.start, func.size())
        .unwrap_or_default()
        .as_chunks::<4>()
        .0
        .iter()
        .enumerate()
        .map(|(n, &word)| (func.start + 4 * n, u32::from_le_bytes(word)))
        .collect()
}

/// The places of `word` in `code` with any destination register, and that register.
fn sets(code: &[(usize, u32)], word: u32) -> Vec<(usize, u32)> {
    code.iter()
        .filter(|&&(_, found)| found & !0x1F == word & !0x1F)
        .map(|&(at, found)| (at, found & 0x1F))
        .collect()
}

/// What the `adrp; add` at `at` points at.
fn pointed(ix: &Index<'_>, at: usize) -> Found<usize> {
    let code = ix
        .image
        .read(at, 8)
        .ok_or_else(|| format!("{at:#x} is unmapped"))?;
    match decode_all(code, at)
        .map(|(_, insn)| insn)
        .collect::<Vec<_>>()[..]
    {
        [Insn::Adrp { rd, page }, Insn::AddImm { rd: to, rn, imm }] if to == rd && rn == rd => {
            Ok(page + imm)
        }
        _ => Err(format!("{at:#x} loads no address")),
    }
}

/// The places after a call of `snap` where the slider's state gets its slowest and its fastest
/// speed, with their registers.
fn state_ends(ix: &Index<'_>, snap: usize) -> Found<Vec<[(usize, u32); 2]>> {
    let ends = [NATIVE_VIDEO[0], NATIVE_VIDEO[6]];
    let (min, max) = (fmov(0, ends[0])?, fmov(0, ends[1])?);
    let mut found = Vec::new();
    for site in ix.call_sites(snap) {
        let Some(func) = ix.function(site) else {
            continue;
        };
        let after = words(ix, &func)
            .into_iter()
            .filter(|&(at, _)| (site + 4..=site + 4 * ENDS_AFTER).contains(&at))
            .collect::<Vec<_>>();
        if let ([min], [max]) = (&sets(&after, min)[..], &sets(&after, max)[..]) {
            found.push([*min, *max]);
        }
    }
    Ok(found)
}

/// The patches that give the video slider the speeds of [`VIDEO`].
pub(super) fn video(ix: &Index<'_>) -> Found<Vec<CodePatch>> {
    let snap = crate::one("nearest video speed", &ix.image.scan(SNAP))?;
    let list = pointed(ix, snap + SNAP_LIST)?;
    let native = bytes_of(&NATIVE_VIDEO);
    if ix.image.read(list, native.len()) != Some(native.as_slice()) {
        return Err(format!("{list:#x} is not the list of video speeds"));
    }

    // The slider with its ends packed, `mov x8, #0x3f000000; movk x8, #0x4000, lsl #48`, and the
    // popout that shows it.
    let high = |value: f32| value.to_bits() >> 16;
    let packed = |ends: [f32; 2], rd: u32| {
        [
            0xD2A0_0000 | high(ends[0]) << 5 | rd,
            0xF2E0_0000 | high(ends[1]) << 5 | rd,
        ]
    };
    let mut sliders = Vec::new();
    for func in ix.funcs(ix.call_sites(snap)).iter() {
        for pair in words(ix, func).windows(2) {
            let rd = pair[0].1 & 0x1F;
            if [pair[0].1, pair[1].1] == packed([NATIVE_VIDEO[0], NATIVE_VIDEO[6]], rd) {
                sliders.push((func.start, pair[0].0, rd));
            }
        }
    }
    let (slider, ends_at, ends_reg) = crate::one("video slider's ends", &sliders)?;
    let narrow = mov_float(0, NATIVE_WIDTH)?;
    let popouts = ix.funcs(ix.call_sites(slider));
    let mut widths = popouts
        .iter()
        .flat_map(|func| sets(&words(ix, func), narrow))
        .collect::<Vec<_>>();
    crate::one("video slider's width", &widths)?;

    // The lists the sliders copy their marks from, as on x86-64.
    let mut lists = vec![list];
    let mut fixed = Vec::new();
    let mut marked = false;
    for at in ix.image.find_data(&native) {
        for (site, _) in ix.loads_of(at..at + 1) {
            if (snap..snap + SNAP_LEN).contains(&site) {
                continue;
            }
            let func = ix
                .function(site)
                .ok_or_else(|| format!("{site:#x} is in no function"))?;
            if func.start == slider {
                marked = true;
            } else {
                fixed.push(func.start);
            }
            lists.push(at);
        }
    }
    lists.sort_unstable();
    lists.dedup();
    if !marked {
        return Err(format!("the video slider {slider:#x} has no list of marks"));
    }

    // The other slider, whole or not there.
    fixed.sort_unstable();
    fixed.dedup();
    let ends = state_ends(ix, snap)?;
    let second = if fixed.is_empty() && ends.is_empty() {
        None
    } else {
        let other = ix.func(crate::one("second video slider", &fixed)?)?;
        let width = sets(&words(ix, &other), narrow);
        widths.push(crate::one("second video slider's width", &width)?);
        Some(crate::one("second video slider's ends", &ends)?)
    };

    let mut patches = Vec::new();
    for &at in &lists {
        put(ix, &mut patches, at, &bytes_of(&VIDEO))?;
    }
    let mut set = |at: usize, word: u32| put(ix, &mut patches, at, &word.to_le_bytes());
    set(snap + SNAP_FIRST, fmov(0, VIDEO[0])?)?;
    if let Some(ends) = second {
        for ((at, rd), value) in ends.into_iter().zip([VIDEO[0], VIDEO[6]]) {
            set(at, fmov(rd, value)?)?;
        }
    }
    for (at, rd) in widths {
        set(at, mov_float(rd, WIDTH)?)?;
    }
    let [low, top] = packed([VIDEO[0], VIDEO[6]], ends_reg);
    set(ends_at, low)?;
    set(ends_at + 4, top)?;
    Ok(patches)
}

/// `allowed`, asking whether the speed lies between the slowest and the fastest of [`VOICE`]:
///
/// ```text
/// fmov s1, #slowest
/// fmov s2, #fastest
/// fcmp s0, s1
/// fccmp s0, s2, #2, ge       ; below it, or no number: carry, which is no `ls`
/// cset w0, ls
/// ret
/// ```
fn range_check() -> Found<[u8; CHECK_LEN]> {
    let code = [
        fmov(1, VOICE[SLOWEST])?,
        fmov(2, VOICE[FASTEST])?,
        0x1E21_2000,
        0x1E22_A402,
        0x1A9F_87E0,
        0xD65F_03C0,
    ];
    let mut bytes = [0; CHECK_LEN];
    for (into, word) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(code) {
        *into = word.to_le_bytes();
    }
    Ok(bytes)
}

/// The patches that give the voice message button the speeds of [`VOICE`]. As on x86-64 the new
/// list takes the bytes [`range_check`] leaves of `allowed`, here to the last one.
pub(super) fn voice(ix: &Index<'_>) -> Found<Vec<CodePatch>> {
    const { assert!(CHECK_LEN + 4 * VOICE.len() == ALLOWED_LEN) };
    let allowed = crate::one("voice message speeds", &ix.image.scan(VOICE_PAIR))?;
    let native = bytes_of(&NATIVE_VOICE);
    let list = pointed(ix, allowed + ALLOWED_LIST)?;
    if pointed(ix, allowed + NEXT_LIST)? != list
        || ix.image.read(list, native.len()) != Some(native.as_slice())
    {
        return Err(format!("{list:#x} is not the list of voice message speeds"));
    }
    let list = allowed + CHECK_LEN;
    let speeds = bytes_of(&VOICE);
    let at = allowed + NEXT_LIST;
    let page = adrp(at, list & !0xFFF, 9).ok_or_else(|| format!("{list:#x} is out of reach"))?;
    let mut patches = Vec::new();
    put(ix, &mut patches, allowed, &range_check()?)?;
    put(ix, &mut patches, list, &speeds)?;
    let next = [
        // mov w10, #size
        (
            allowed + NEXT_SIZE,
            0x5280_000A | (speeds.len() as u32) << 5,
        ),
        (at, page),
        // add x9, x9, #offset
        (at + 4, 0x9100_0129 | (list as u32 & 0xFFF) << 10),
        // and x8, x8, #(count - 1)
        (
            allowed + NEXT_MASK,
            0x9240_0108 | (VOICE.len().ilog2() - 1) << 10,
        ),
    ];
    for (site, word) in next {
        put(ix, &mut patches, site, &word.to_le_bytes())?;
    }
    Ok(patches)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::test_image::{BASE, arm64};

    /// The words of a pattern, its unknown bytes 0.
    fn words_of(pattern: Pattern) -> Vec<u32> {
        let bytes = pattern
            .to_string()
            .split_ascii_whitespace()
            .map(|token| u8::from_str_radix(token, 16).unwrap_or(0))
            .collect::<Vec<_>>();
        bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&word| u32::from_le_bytes(word))
            .collect()
    }

    /// `allowed` and `next` at `BASE` with their list of `speeds` after them; the tolerance is not
    /// looked at.
    fn pair(speeds: &[f32]) -> Vec<u32> {
        let mut code = words_of(VOICE_PAIR);
        let list = BASE + 4 * code.len();
        for (at, rd) in [(ALLOWED_LIST, 8), (NEXT_LIST, 9)] {
            code[at / 4] = adrp(BASE + at, list & !0xFFF, rd).unwrap();
            code[at / 4 + 1] = 0x9100_0000 | (list as u32 & 0xFFF) << 10 | rd << 5 | rd;
        }
        code.extend(speeds.iter().map(|speed| speed.to_bits()));
        code
    }

    fn patched(code: &[u32]) -> Found<Vec<u32>> {
        let patches = arm64(code, voice)?;
        let mut out = code.to_vec();
        for patch in patches {
            assert_eq!((patch.len, patch.site % 4), (4, 0));
            let word = |bytes: [u8; 8]| u32::from_le_bytes(bytes[..4].try_into().unwrap());
            let at = &mut out[(patch.site - BASE) / 4];
            assert_eq!(*at, word(patch.shipped));
            *at = word(patch.patched);
        }
        Ok(out)
    }

    #[test]
    fn the_voice_list_of_eight_fills_the_rest_of_the_first_function() {
        let shipped = pair(&NATIVE_VOICE);
        let code = patched(&shipped).unwrap();
        let list = CHECK_LEN / 4;
        let speeds = code[list..list + 8]
            .iter()
            .map(|&bits| f32::from_bits(bits));
        assert!(speeds.eq(VOICE));
        let read = arm64(&code, |ix| pointed(ix, BASE + NEXT_LIST));
        assert_eq!(read, Ok(BASE + CHECK_LEN));
        assert_eq!(code[NEXT_SIZE / 4], 0x5280_040A); // mov w10, #0x20
        assert_eq!(code[NEXT_MASK / 4], 0x9240_0908); // and x8, x8, #7
        // Nothing else of `next` changes, and the client's own list stays.
        let changed = (ALLOWED_LEN / 4..code.len())
            .filter(|&n| code[n] != shipped[n])
            .all(|n| [NEXT_SIZE, NEXT_LIST, NEXT_LIST + 4, NEXT_MASK].contains(&(4 * n)));
        assert!(changed);
    }

    #[test]
    fn other_speeds_or_two_pairs_are_left_alone() {
        assert!(patched(&pair(&[0.75, 1.0, 1.5, 2.5])).is_err());
        let twice = [pair(&NATIVE_VOICE), pair(&NATIVE_VOICE)].concat();
        assert!(patched(&twice).is_err());
    }

    #[test]
    fn a_speed_is_one_instruction() {
        // As the assembler writes them.
        assert_eq!(fmov(0, 0.5), Ok(0x1E2C_1000));
        assert_eq!(fmov(1, 2.0), Ok(0x1E20_1001));
        assert_eq!(fmov(0, 0.75), Ok(0x1E2D_1000));
        assert_eq!(fmov(0, 0.25), Ok(0x1E2A_1000));
        assert_eq!(fmov(1, 3.0), Ok(0x1E21_1001));
        assert!(fmov(0, 0.0).is_err() && fmov(0, 292.0).is_err());
        assert_eq!(mov_float(8, NATIVE_WIDTH), Ok(0x52A8_7248));
        assert_eq!(mov_float(8, WIDTH), Ok(0x52A8_7E08));
        assert!(mov_float(8, 0.1).is_err());
    }
}
