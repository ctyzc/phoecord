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
