//! The quick switcher's functions on macOS arm64, read on Stable 2.0.102170 and Canary
//! 2.0.102275. They are the ones of x86-64 and the result and the rows have the same layout; what
//! differs is how each part is written:
//! - the result's address arrives in `x8` and stays in one register up to the end, as the typed
//!   prefix does from the parser's answer on;
//! - a row's size is a `mov` before a `madd`, so it is read where the search puts a row in front
//!   of the others: the rows are moved up by one row and that many bytes are copied in;
//! - `Some(id)` is often one `stp` of a register that holds 1 and the id's;
//! - the constants written to a row sit in registers, which [`walk`] follows.

use std::collections::{BTreeSet, HashMap};

use super::{Out, PREFIX, QUERY_LEN, ROWS};
use crate::{
    Found,
    arm64::{FloatAccess, Insn, Reg, cond, float_access},
    index::{
        Func, Isa, Native, Op, Step, Value,
        flow::{Regs, Val, calls, imm_of, walk},
    },
    one, only,
};

/// The size argument of a copy, the source and the destination, which is also the first argument.
const FIRST: usize = 0;
const SECOND: usize = 1;
const SIZE: usize = 2;
/// Where the address of a result returned through memory arrives.
const SLOT: usize = 8;

/// A function's steps, each with what the registers hold before it.
pub(super) struct Code(Vec<(Step, Regs)>);

/// One store: what its address is counted from, how many bytes it writes there and, when a
/// general register is stored, that register.
#[derive(Clone, Copy, Debug)]
struct Stored {
    base: Reg,
    offset: isize,
    size: usize,
    from: Option<Reg>,
}

pub(super) fn read(func: &Func<'_>) -> Code {
    code(&func.steps())
}

fn code(steps: &[Step]) -> Code {
    let mut read = Vec::with_capacity(steps.len());
    walk(Isa::Aarch64, steps, |_, step, regs| {
        read.push((*step, *regs))
    });
    Code(read)
}

const fn insn(step: &Step) -> Insn {
    match step.native {
        Native::Arm64(insn) => insn,
        _ => Insn::Other(0),
    }
}

/// What `step` stores, a pair as two.
fn stores(step: &Step) -> impl Iterator<Item = Stored> {
    let both = match step.op {
        Op::Store {
            value: Value::Reg(reg),
            base,
            offset,
            size,
        } => [
            Some(Stored {
                base,
                offset,
                size: size.into(),
                from: Some(reg),
            }),
            None,
        ],
        Op::StorePair {
            values: [low, high],
            base,
            offset,
            size,
        } => [(low, 0), (high, isize::from(size))].map(|(reg, by)| {
            Some(Stored {
                base,
                offset: offset + by,
                size: size.into(),
                from: Some(reg),
            })
        }),
        _ => match float_access(insn(step)) {
            Some(FloatAccess {
                load: false,
                regs: (_, second),
                base,
                offset,
                size,
            }) => {
                let at = |offset| Stored {
                    base,
                    offset,
                    size,
                    from: None,
                };
                [
                    Some(at(offset)),
                    second.map(|_| at(offset + size.cast_signed())),
                ]
            }
            _ => [None, None],
        },
    };
    both.into_iter().flatten()
}

/// Whether the step after `step` may not be the next one run, or its registers may be others.
fn breaks(step: &Step) -> bool {
    calls(step)
        || matches!(step.op, Op::Branch(_) | Op::Jump(_) | Op::Ret)
        || matches!(insn(step), Insn::Br { .. })
}

/// The constant a comparison with `reg` has.
const fn compared(step: &Step) -> Option<(Reg, u64)> {
    match step.op {
        Op::Cmp { reg, value } => Some((reg, value)),
        _ => None,
    }
}

impl Code {
    fn stack(&self, n: usize, reg: usize) -> Option<isize> {
        match self.0.get(n)?.1.get(reg)? {
            Val::Stack(at) => Some(*at),
            _ => None,
        }
    }

    /// Where in the frame `stored`, which step `n` makes, goes.
    fn frame(&self, n: usize, stored: &Stored) -> Option<isize> {
        self.stack(n, stored.base.into())
            .map(|at| at + stored.offset)
    }

    /// The stores to the frame, with their steps and places.
    fn framed(&self) -> impl Iterator<Item = (usize, isize, Stored)> {
        self.0.iter().enumerate().flat_map(move |(n, (step, _))| {
            stores(step).filter_map(move |stored| Some((n, self.frame(n, &stored)?, stored)))
        })
    }

    /// The constant `stored`, made by step `n`, writes.
    fn constant(&self, n: usize, stored: &Stored) -> Option<u64> {
        imm_of(Value::Reg(stored.from?), &self.0.get(n)?.1)
    }

    /// The calls that are given `size` as their third argument, with the registers.
    fn copies(&self, size: usize) -> impl Iterator<Item = &Regs> {
        self.0
            .iter()
            .filter(move |(step, regs)| calls(step) && regs[SIZE] == Val::Imm(size as u64))
            .map(|(_, regs)| regs)
    }

    /// The steps a run of the function can get to, which leaves out its cleanup after a panic. All
    /// of them when a jump table hides where some paths go.
    fn reachable(&self) -> Vec<&Step> {
        let steps = self.0.iter().map(|(step, _)| step).collect::<Vec<_>>();
        if steps
            .iter()
            .any(|step| matches!(insn(step), Insn::Br { .. }))
        {
            return steps;
        }
        let places = steps
            .iter()
            .enumerate()
            .map(|(n, step)| (step.at, n))
            .collect::<HashMap<_, _>>();
        let mut seen = vec![false; steps.len()];
        let mut left = vec![0];
        while let Some(n) = left.pop() {
            let (Some(step), Some(seen)) = (steps.get(n), seen.get_mut(n)) else {
                continue;
            };
            if std::mem::replace(seen, true) {
                continue;
            }
            if let Op::Branch(target) | Op::Jump(target) = step.op {
                left.extend(places.get(&target));
            }
            if !matches!(step.op, Op::Jump(_) | Op::Ret) {
                left.push(n + 1);
            }
        }
        steps
            .into_iter()
            .zip(seen)
            .filter_map(|(step, seen)| seen.then_some(step))
            .collect()
    }

    /// Whether a register is compared with `value` here.
    pub(super) fn compares(&self, value: u64) -> bool {
        self.0
            .iter()
            .any(|(step, _)| compared(step).is_some_and(|(_, v)| v == value))
    }
}

/// [`super::result`] on arm64: the straight end of the search that writes the `String`, the `Vec`
/// and the prefix through the register that kept `x8`.
pub(super) fn result(code: &Code) -> Option<Out> {
    let out = code
        .0
        .iter()
        .take_while(|(step, _)| !calls(step))
        .find_map(|(step, _)| match step.op {
            Op::Move { dst, src } if usize::from(src) == SLOT => Some(dst),
            _ => None,
        })?;
    let mut found = BTreeSet::new();
    let mut start = 0;
    for n in 0..code.0.len() {
        if !breaks(&code.0[n].0) {
            continue;
        }
        if let Some(parts) = written(code, start, n, out)
            && let Some(row_size) = moved_up(code, parts.rows)
            && let Some(no_prefix) = skipped_for(code, start, n, parts.prefix)
        {
            found.insert((row_size, no_prefix));
        }
        start = n + 1;
    }
    match found.into_iter().collect::<Vec<_>>()[..] {
        [(row_size, no_prefix)] => Some(Out {
            prefix: PREFIX,
            no_prefix,
            row_size,
        }),
        _ => None,
    }
}

/// What the search's end writes the result from.
#[derive(Clone, Copy, Debug)]
struct Parts {
    /// Where the frame has the rows' `Vec`.
    rows: isize,
    /// The register with the prefix.
    prefix: Reg,
}

/// The parts when the steps `start..end` write the search's result through `out` and nothing
/// else.
fn written(code: &Code, start: usize, end: usize, out: Reg) -> Option<Parts> {
    // The frame's slot each vector register was last loaded from.
    let mut vectors = [None::<isize>; 32];
    let mut parts = Vec::new();
    for n in start..end {
        let (step, regs) = &code.0[n];
        if let Some(FloatAccess {
            load: true,
            regs: (to, None),
            base,
            offset,
            size: 16,
        }) = float_access(insn(step))
        {
            vectors[usize::from(to)] = code.stack(n, base.into()).map(|at| at + offset);
            continue;
        }
        for stored in stores(step).filter(|stored| stored.base == out) {
            let from = match stored.from {
                Some(reg) => match regs[usize::from(reg)] {
                    Val::Spilled { slot, bias: 0 } => Some(slot),
                    _ => None,
                },
                None => match float_access(insn(step))?.regs {
                    (reg, None) => vectors[usize::from(reg)],
                    _ => None,
                },
            };
            parts.push((stored, from));
        }
    }
    let at = |offset: usize, size: usize| {
        parts
            .iter()
            .find(|(stored, _)| usize::try_from(stored.offset) == Ok(offset) && stored.size == size)
    };
    let slot = |offset, size| at(offset, size).and_then(|&(_, from)| from);
    let (query, query_len) = (slot(0, 16)?, slot(QUERY_LEN, 8)?);
    let (rows, len) = (slot(ROWS, 16)?, slot(ROWS + 0x10, 8)?);
    let prefix = at(PREFIX, 1)?.0.from?;
    (parts.len() == 5 && query_len == query + 0x10 && len == rows + 0x10)
        .then_some(Parts { rows, prefix })
}

/// The row size: the search puts a row first by moving the others up by one and copying the new
/// one over the first, all through the `Vec`'s pointer.
fn moved_up(code: &Code, rows: isize) -> Option<usize> {
    let first = Val::Spilled {
        slot: rows + 8,
        bias: 0,
    };
    let sizes = code
        .0
        .iter()
        .filter(|(step, regs)| calls(step) && regs[SECOND] == first)
        .filter_map(|(_, regs)| match regs[FIRST] {
            Val::Spilled { slot, bias } if slot == rows + 8 => usize::try_from(bias).ok(),
            _ => None,
        })
        .collect::<BTreeSet<_>>();
    match sizes.into_iter().collect::<Vec<_>>()[..] {
        [size]
            if size >= 32
                && size.is_multiple_of(8)
                && code
                    .copies(size)
                    .any(|regs| regs[FIRST] == first && matches!(regs[SECOND], Val::Stack(_))) =>
        {
            Some(size)
        }
        _ => None,
    }
}

/// The prefix byte when none was typed: the one that goes straight to the end at `start..end`,
/// past what puts the prefix's heading first. The register must hold nothing but one byte of the
/// frame.
fn skipped_for(code: &Code, start: usize, end: usize, prefix: Reg) -> Option<u8> {
    let mut loads = 0;
    for step in code.reachable() {
        if step.writes >> prefix & 1 == 0 {
            continue;
        }
        match step.op {
            Op::Load { base, size: 1, .. } if base == Isa::Aarch64.sp() => loads += 1,
            // The caller's value taken back.
            Op::LoadPair { base, .. } if base == Isa::Aarch64.sp() => {}
            _ => return None,
        }
    }
    let ends = code.0[start..end]
        .iter()
        .map(|(step, _)| step.at)
        .collect::<BTreeSet<_>>();
    let values = code
        .0
        .windows(2)
        .filter_map(|pair| {
            let (reg, value) = compared(&pair[0].0)?;
            let to_end = matches!(
                insn(&pair[1].0),
                Insn::BCond { cond: cond::EQ, target } if ends.contains(&target)
            );
            (reg == prefix && to_end).then(|| u8::try_from(value).ok())?
        })
        .collect::<BTreeSet<_>>();
    match values.into_iter().collect::<Vec<_>>()[..] {
        [value] if loads == 1 => Some(value),
        _ => None,
    }
}

/// [`super::kind_field`] on arm64: a row is copied up to the kind, the byte there compared with a
/// constant and the same constant written into the row it became.
pub(super) fn kind_field(code: &Code, row_size: usize) -> Option<usize> {
    let steps = code.0.iter().any(|(step, _)| {
        matches!(step.op, Op::Offset { reg, base, offset }
            if reg == base && offset == row_size.cast_signed())
    });
    if !steps {
        return None;
    }
    let constants = code
        .0
        .iter()
        .filter_map(|(step, _)| compared(step))
        .map(|(_, value)| value)
        .collect::<BTreeSet<_>>();
    let mut read = BTreeSet::new();
    let mut set = BTreeSet::new();
    for (n, (step, _)) in code.0.iter().enumerate() {
        if let Op::Load {
            base,
            offset,
            size: 1,
            ..
        } = step.op
            && code.stack(n, base.into()).is_none()
        {
            read.insert(offset);
        }
        set.extend(
            stores(step)
                .filter(|stored| {
                    stored.size == 1
                        && code.frame(n, stored).is_none()
                        && code
                            .constant(n, stored)
                            .is_some_and(|v| constants.contains(&v))
                })
                .map(|stored| stored.offset),
        );
    }
    let both = read
        .intersection(&set)
        .filter_map(|&at| usize::try_from(at).ok())
        .filter(|&at| at < row_size && code.copies(at).next().is_some())
        .collect::<Vec<_>>();
    match both[..] {
        [at] => Some(at),
        _ => None,
    }
}

/// Where in the frame the rows are that `code` copies out whole.
fn copied_rows(code: &Code, row_size: usize) -> BTreeSet<isize> {
    code.copies(row_size)
        .filter_map(|regs| match regs[SECOND] {
            Val::Stack(at) => Some(at),
            _ => None,
        })
        .collect()
}

/// The frame's words that get 1 while the word after them gets a register that is no constant,
/// with the step: `Some(id)`.
fn somes(code: &Code) -> Vec<(usize, isize)> {
    let words = code
        .framed()
        .filter(|(.., stored)| stored.size == 8)
        .collect::<Vec<_>>();
    words
        .iter()
        .filter(|(n, _, stored)| code.constant(*n, stored) == Some(1))
        .filter(|(n, tag, _)| {
            words.iter().any(|(m, at, stored)| {
                (*n..=n + 3).contains(m)
                    && *at == tag + 8
                    && stored.from.is_some()
                    && code.constant(*m, stored).is_none()
            })
        })
        .map(|&(n, tag, _)| (n, tag))
        .collect()
}

/// [`super::channel_row`] on arm64.
pub(super) fn channel_row(code: &Code, row_size: usize) -> Option<(usize, usize)> {
    let rows = copied_rows(code, row_size);
    let mut found = BTreeSet::new();
    for (n, tag) in somes(code) {
        let Some(&row) = rows
            .iter()
            .find(|&&row| (row..row + row_size.cast_signed()).contains(&tag))
        else {
            continue;
        };
        // The last call before it that was given the row to fill.
        let made = code.0[..n]
            .iter()
            .rev()
            .find_map(|(step, regs)| match step.op {
                Op::Call(target)
                    if [FIRST, SLOT]
                        .iter()
                        .any(|&reg| regs[reg] == Val::Stack(row)) =>
                {
                    Some(target)
                }
                _ => None,
            });
        if let Some(made) = made {
            found.insert(((tag - row).cast_unsigned(), made));
        }
    }
    match found.into_iter().collect::<Vec<_>>()[..] {
        [one] => Some(one),
        _ => None,
    }
}

/// [`super::user_row_layout`] on arm64.
pub(super) fn user_row_layout(code: &Code, row_size: usize, kind: usize) -> Found<(usize, u8)> {
    let rows = copied_rows(code, row_size).into_iter().collect::<Vec<_>>();
    let row = one("quick switcher user row", &rows)?;
    let ids = somes(code)
        .into_iter()
        .filter(|(_, tag)| (row..row + row_size.cast_signed()).contains(tag))
        .map(|(_, tag)| (tag - row).cast_unsigned())
        .collect();
    let user_id = only(ids, "quick switcher user id")?;
    let at = row + kind.cast_signed();
    let mut kinds = Vec::new();
    for (n, place, stored) in code.framed() {
        if !(place..place + stored.size.cast_signed()).contains(&at) {
            continue;
        }
        let Some(value) = code.constant(n, &stored) else {
            return Err("a user row's kind is not a constant".into());
        };
        kinds.push(value.to_le_bytes()[(at - place).cast_unsigned()]);
    }
    Ok((user_id, only(kinds, "quick switcher user kind")?))
}

/// [`super::drops_row`] on arm64: `ldr x8, [row, #at]` (moving the base there or not) and
/// `cmn x8, #1` for each optional string, and an `Arc` let go of.
pub(super) fn drops_row(code: &Code, row_size: usize) -> bool {
    let optional = code
        .0
        .windows(2)
        .filter_map(|pair| {
            let Insn::CmnImm {
                rn,
                imm: 1,
                wide: true,
            } = insn(&pair[1].0)
            else {
                return None;
            };
            match insn(&pair[0].0) {
                Insn::Load {
                    rt,
                    offset,
                    size: 8,
                    ..
                } if rt == rn => Some(offset),
                Insn::Writeback {
                    rt,
                    imm,
                    load: true,
                    ..
                } if rt == rn => usize::try_from(imm).ok(),
                _ => None,
            }
        })
        .collect::<BTreeSet<_>>();
    optional.len() >= 4
        && optional
            .iter()
            .all(|&at| at > 0 && at < row_size && at.is_multiple_of(8))
        && code
            .0
            .iter()
            .any(|(step, _)| matches!(insn(step), Insn::LdAdd { size: 8, .. }))
}

/// [`super::looped`] on arm64.
pub(super) fn looped(code: &Code, callee: usize, row_size: usize) -> bool {
    code.0.windows(2).enumerate().any(|(n, pair)| {
        let (Op::Move { dst, src: row }, Op::Call(target)) = (pair[0].0.op, pair[1].0.op) else {
            return false;
        };
        usize::from(dst) == FIRST
            && target == callee
            && code.0[n + 2..].iter().take(12).any(|(step, _)| {
                matches!(step.op, Op::Offset { reg, base, offset }
                    if reg == row && base == row && offset == row_size.cast_signed())
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        image::Format,
        index::{
            op,
            test_image::{BASE, image},
        },
    };

    const SIZE: usize = 0x220;
    const KIND: usize = 0x219;
    /// `bl` 0x1000 bytes on.
    const CALL: u32 = 0x9400_0400;
    const RET: u32 = 0xD65F_03C0;

    fn read(words: &[u32]) -> Code {
        let bytes = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        let img = image(Format::MachO, bytes);
        code(&op::decode(
            &img,
            Isa::Aarch64,
            BASE,
            BASE + 4 * words.len(),
        ))
    }

    /// `words` with the one at `at` replaced.
    fn with(words: &[u32], at: usize, word: u32) -> Code {
        let mut words = words.to_vec();
        words[at] = word;
        read(&words)
    }

    /// The search's parts that count: the prefix read and tested, a row put in front of the
    /// others, and the end.
    const SEARCH: [u32; 27] = [
        0xD11C_03FF, // sub sp, sp, #0x700
        0xAA08_03FC, // mov x28, x8
        CALL,
        0x3949_63F5, // ldrb w21, [sp, #0x258]
        0x7103_FEBF, // cmp w21, #0xff
        0x5400_0140, // b.eq the end at 15
        0xF942_43F7, // ldr x23, [sp, #0x480]
        0xF942_3FF6, // ldr x22, [sp, #0x478]
        0x9108_82C0, // add x0, x22, #0x220
        0xAA16_03E1, // mov x1, x22
        CALL,
        0x9109_03E1, // add x1, sp, #0x240
        0xAA16_03E0, // mov x0, x22
        0x5280_4402, // mov w2, #0x220
        CALL,
        0x3DC0_1FE0, // ldr q0, [sp, #0x70]
        0x3D80_0380, // str q0, [x28]
        0xF940_43E8, // ldr x8, [sp, #0x80]
        0xF900_0B88, // str x8, [x28, #0x10]
        0x3DC1_1FE0, // ldr q0, [sp, #0x470]
        0x3C81_8380, // stur q0, [x28, #0x18]
        0xF942_43E8, // ldr x8, [sp, #0x480]
        0xF900_1788, // str x8, [x28, #0x28]
        0x3900_C395, // strb w21, [x28, #0x30]
        0x9102_83E0, // add x0, sp, #0xa0
        CALL,
        RET,
    ];

    #[test]
    fn the_searchs_result_gives_the_row_size_and_no_prefix() {
        assert_eq!(
            result(&read(&SEARCH)),
            Some(Out {
                prefix: 0x30,
                no_prefix: 0xff,
                row_size: SIZE
            })
        );
    }

    #[test]
    fn a_result_with_other_parts_is_no_match() {
        for (at, word) in [
            (21, 0xF942_47E8), // the length of something else: ldr x8, [sp, #0x488]
            (13, 0x5280_4322), // another size copied in: mov w2, #0x219
            (6, 0x3949_67F5),  // the prefix read twice: ldrb w21, [sp, #0x259]
            (5, 0x5400_0120),  // the test goes elsewhere: b.eq 14
            (23, 0xD503_201F), // no prefix written: nop
        ] {
            assert_eq!(result(&with(&SEARCH, at, word)), None, "word {at}");
        }
    }

    /// Past its end a function only undoes a panic, which may put anything in the prefix's
    /// register.
    #[test]
    fn a_landing_pad_does_not_count_as_a_prefix() {
        let mut words = SEARCH.to_vec();
        words.extend([0xAA00_03F5, CALL]); // mov x21, x0
        assert_eq!(result(&read(&words)), result(&read(&SEARCH)));
        assert!(result(&read(&words)).is_some());
    }

    const SET_APART: [u32; 10] = [
        0x5280_00F8, // mov w24, #7
        0x9101_83E0, // add x0, sp, #0x60
        0xAA14_03E1, // mov x1, x20
        0x5280_4322, // mov w2, #0x219
        CALL,
        0x3948_669A, // ldrb w26, [x20, #0x219]
        0x7100_1F5F, // cmp w26, #7
        0x3908_66B8, // strb w24, [x21, #0x219]
        0x9108_8294, // add x20, x20, #0x220
        RET,
    ];

    #[test]
    fn the_step_that_sets_a_kind_apart_gives_its_place() {
        assert_eq!(kind_field(&read(&SET_APART), SIZE), Some(KIND));
        assert_eq!(kind_field(&read(&SET_APART), 0x228), None);
        // strb w24, [x21, #0x218]
        assert_eq!(kind_field(&with(&SET_APART, 7, 0x3908_62B8), SIZE), None);
    }

    const CHANNEL_ROW: [u32; 11] = [
        0xD112_43FF, // sub sp, sp, #0x490
        0x9108_C3E0, // add x0, sp, #0x230
        CALL,
        0x5280_0028, // mov w8, #1
        0xF901_1BE8, // str x8, [sp, #0x230]
        0xF901_1FF4, // str x20, [sp, #0x238]
        0x9100_43E0, // add x0, sp, #0x10
        0x9108_C3E1, // add x1, sp, #0x230
        0x5280_4402, // mov w2, #0x220
        CALL,
        RET,
    ];

    #[test]
    fn a_direct_messages_row_gives_the_channel_and_the_users_row_maker() {
        let maker = BASE + 2 * 4 + 0x1000;
        assert_eq!(channel_row(&read(&CHANNEL_ROW), SIZE), Some((0, maker)));
        // No call was given the row: it was not another's.
        let other = with(&CHANNEL_ROW, 1, 0x9100_43E0);
        assert_eq!(channel_row(&other, SIZE), None);
        // The `Some` is outside the row.
        let mut words = CHANNEL_ROW;
        words[4] = 0xF901_13E8; // str x8, [sp, #0x220]
        words[5] = 0xF901_17F4; // str x20, [sp, #0x228]
        assert_eq!(channel_row(&read(&words), SIZE), None);
    }

    /// A user's row maker with its kind in the last byte of a word.
    const USER_ROW: [u32; 13] = [
        0xD10A_43FF, // sub sp, sp, #0x290
        0x9101_43F4, // add x20, sp, #0x50
        0x9108_5A89, // add x9, x20, #0x216
        0x52A0_600A, // mov w10, #0x3000000
        0xB900_013F, // str wzr, [x9]
        0xD503_201F, // nop
        0x5280_0029, // mov w9, #1
        0xA907_23E9, // stp x9, x8, [sp, #0x70]
        0x9101_43E1, // add x1, sp, #0x50
        0xAA13_03E0, // mov x0, x19
        0x5280_4402, // mov w2, #0x220
        CALL,
        RET,
    ];

    #[test]
    fn a_users_row_gives_the_id_and_the_kind() {
        let layout = |code: &Code| user_row_layout(code, SIZE, KIND);
        assert_eq!(layout(&read(&USER_ROW)), Ok((0x20, 0)));
        // str w10, [x9]
        assert_eq!(layout(&with(&USER_ROW, 4, 0xB900_012A)), Ok((0x20, 3)));
        // Two constant `Some`s: which is the user's is not known. stp x9, x8, [sp, #0x90]
        let mut words = USER_ROW.to_vec();
        words.insert(8, 0xA909_23E9);
        assert!(layout(&read(&words)).is_err());
        // strb w0, [sp, #0x269]: not a kind of its own.
        assert!(layout(&with(&USER_ROW, 5, 0x3909_A7E0)).is_err());
    }

    const DROP: [u32; 14] = [
        0xAA00_03F3, // mov x19, x0
        0xF940_FC08, // ldr x8, [x0, #0x1f8]
        0x9280_0009, // mov x9, #-1
        0xF869_0108, // ldaddl x9, x8, [x8]
        0xAA13_03F4, // mov x20, x19
        0xF849_8E88, // ldr x8, [x20, #0x98]!
        0xB100_051F, // cmn x8, #1
        0xF84B_0E88, // ldr x8, [x20, #0xb0]!
        0xB100_051F,
        0xF940_E668, // ldr x8, [x19, #0x1c8]
        0xB100_051F,
        0xF940_F268, // ldr x8, [x19, #0x1e0]
        0xB100_051F,
        RET,
    ];

    #[test]
    fn a_row_drop_lets_go_of_an_arc_and_optional_strings() {
        assert!(drops_row(&read(&DROP), SIZE));
        // No `Arc`, three strings, a string past the row.
        assert!(!drops_row(&with(&DROP, 3, 0xD503_201F), SIZE));
        assert!(!drops_row(&with(&DROP, 12, 0xD503_201F), SIZE));
        assert!(!drops_row(&read(&DROP), 0x1e0));
    }

    #[test]
    fn a_row_drop_is_called_over_rows() {
        const LOOP: [u32; 4] = [
            0xAA16_03E0, // mov x0, x22
            CALL,
            0x9108_82D6, // add x22, x22, #0x220
            RET,
        ];
        let callee = BASE + 4 + 0x1000;
        assert!(looped(&read(&LOOP), callee, SIZE));
        assert!(!looped(&read(&LOOP), callee + 4, SIZE));
        // add x22, x22, #0x228
        assert!(!looped(&with(&LOOP, 2, 0x9108_A2D6), callee, SIZE));
    }
}
